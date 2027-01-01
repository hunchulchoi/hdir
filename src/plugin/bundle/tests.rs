use std::fs;
use std::io::Write;

use super::*;
use crate::plugin::testkit::{self, fake_verify, members, plugin, write_folder};

type Zip = zip::ZipWriter<fs::File>;
type Tar = tar::Builder<flate2::write::GzEncoder<fs::File>>;
type Members = Vec<(String, Vec<u8>)>;

fn zip_of(path: &Path, members: &[(String, Vec<u8>)], more: impl FnOnce(&mut Zip)) {
    let mut z = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in members {
        z.start_file(name.as_str(), options).unwrap();
        z.write_all(bytes).unwrap();
    }
    more(&mut z);
    z.finish().unwrap();
}

/// A member with this name exactly: the builder would refuse some of them.
fn tar_member(t: &mut Tar, name: &str, kind: tar::EntryType, bytes: &[u8]) {
    let mut h = tar::Header::new_gnu();
    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    h.set_entry_type(kind);
    h.set_size(bytes.len() as u64);
    h.set_mode(0o644);
    h.set_cksum();
    t.append(&h, bytes).unwrap();
}

fn tar_of(path: &Path, members: &[(String, Vec<u8>)], more: impl FnOnce(&mut Tar)) {
    let out = fs::File::create(path).unwrap();
    let gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    let mut t = tar::Builder::new(gz);
    for (name, bytes) in members {
        tar_member(&mut t, name, tar::EntryType::Regular, bytes);
    }
    more(&mut t);
    t.into_inner().unwrap().finish().unwrap();
}

fn under(prefix: &str, m: &[(String, Vec<u8>)]) -> Members {
    m.iter()
        .map(|(n, b)| (format!("{prefix}{n}"), b.clone()))
        .collect()
}

fn read_all(b: &Bundle) -> Result<usize, String> {
    let (entries, _) = b.index.for_os("linux");
    entries.iter().try_fold(0, |n, e| Ok(n + b.read(e)?.len()))
}

#[test]
fn a_folder_a_zip_and_a_tar_gz_at_the_top_or_one_down() {
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1"), plugin("b", "2")]);
    for (i, prefix) in ["", "hdir_plugins-signed/"].into_iter().enumerate() {
        let inside = under(prefix, &m);
        let dir = tmp.path().join(format!("folder {i} 한글's"));
        write_folder(&dir, &inside);
        let zip = tmp.path().join(format!("{i}.zip"));
        zip_of(&zip, &inside, |_| {});
        // the index comes last, as it may
        let mut back = inside.clone();
        back.reverse();
        let tar = tmp.path().join(format!("{i}.tar.gz"));
        tar_of(&tar, &back, |_| {});
        let dotted = tmp.path().join(format!("{i}.dot.tgz"));
        tar_of(&dotted, &under("./", &inside), |_| {});
        for path in [dir, zip, tar, dotted] {
            let b = testkit::open(&path).unwrap();
            assert_eq!(b.index.serial, 5, "{path:?}");
            assert_eq!(read_all(&b), Ok(4), "{path:?}");
        }
    }
}

#[test]
fn what_is_no_bundle_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let text = tmp.path().join("a.zip");
    fs::write(&text, "not a zip").unwrap();
    for path in [tmp.path().join("gone"), empty, text] {
        assert!(testkit::open(&path).is_err(), "{path:?}");
    }
    let m = members(5, &[plugin("a", "1")]);
    let without = |name: &str| -> Members { m.iter().filter(|x| x.0 != name).cloned().collect() };
    for name in ["index.json", "index.json.minisig"] {
        let dir = tmp.path().join(format!("no {name}"));
        write_folder(&dir, &without(name));
        assert!(testkit::open(&dir).is_err(), "{name}");
        let zip = tmp.path().join(format!("no {name}.zip"));
        zip_of(&zip, &without(name), |_| {});
        assert!(testkit::open(&zip).is_err(), "{name}");
    }
    let two = tmp.path().join("two");
    write_folder(&two, &under("x/", &m));
    write_folder(&two, &under("y/", &m));
    assert!(testkit::open(&two).is_err(), "which one?");
    let deep = tmp.path().join("deep");
    write_folder(&deep, &under("x/y/", &m));
    assert!(testkit::open(&deep).is_err());
}

#[test]
fn the_signature_is_checked_before_the_index_is_read() {
    let tmp = tempfile::tempdir().unwrap();
    let m = [
        ("index.json".to_string(), b"not json".to_vec()),
        ("index.json.minisig".to_string(), b"junk".to_vec()),
    ];
    write_folder(tmp.path(), &m);
    let why = testkit::open(tmp.path()).unwrap_err();
    assert!(why.contains("bad signature"), "{why}");
}

#[test]
fn the_serial_of_the_signature_and_of_the_index_are_the_same() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = members(5, &[plugin("a", "1")]);
    m[1].1 = b"6".to_vec();
    write_folder(tmp.path(), &m);
    let why = testkit::open(tmp.path()).unwrap_err();
    assert!(why.contains('5') && why.contains('6'), "{why}");
}

#[test]
fn another_size_or_hash_and_a_missing_file_give_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1")]);
    let script = "plugins/a/list.sh";
    let dir = tmp.path().join("b");
    write_folder(&dir, &m);
    let b = testkit::open(&dir).unwrap();
    let good = m.iter().find(|x| x.0 == script).unwrap().1.clone();
    let mut same_size = good.clone();
    *same_size.last_mut().unwrap() ^= 1;
    for bytes in [same_size, [&good[..], b"x"].concat(), good[1..].to_vec()] {
        fs::write(dir.join(script), bytes).unwrap();
        assert!(read_all(&b).is_err());
    }
    fs::remove_file(dir.join(script)).unwrap();
    assert!(read_all(&b).is_err());
    let zip = tmp.path().join("short.zip");
    zip_of(&zip, &m[..m.len() - 1], |_| {});
    assert!(read_all(&testkit::open(&zip).unwrap()).is_err());
}

#[cfg(unix)]
#[test]
fn links_in_a_folder_are_not_followed() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1")]);
    let dir = tmp.path().join("b");
    write_folder(&dir, &m);
    let away = tmp.path().join("away");
    fs::rename(dir.join("plugins/a"), &away).unwrap();
    symlink(&away, dir.join("plugins/a")).unwrap();
    assert!(read_all(&testkit::open(&dir).unwrap()).is_err(), "a folder");
    fs::remove_file(dir.join("plugins/a")).unwrap();
    fs::rename(&away, dir.join("plugins/a")).unwrap();
    let file = dir.join("plugins/a/list.sh");
    fs::rename(&file, &away).unwrap();
    symlink(&away, &file).unwrap();
    assert!(read_all(&testkit::open(&dir).unwrap()).is_err(), "a file");
    fs::rename(dir.join("index.json"), tmp.path().join("i")).unwrap();
    symlink(tmp.path().join("i"), dir.join("index.json")).unwrap();
    assert!(testkit::open(&dir).is_err(), "the index");
}

#[test]
fn links_devices_and_dots_in_an_archive_are_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1")]);
    let script = "plugins/a/list.sh";
    let body = m.iter().find(|x| x.0 == script).unwrap().1.clone();
    let rest: Members = m.iter().filter(|x| x.0 != script).cloned().collect();
    let kinds = [
        tar::EntryType::Symlink,
        tar::EntryType::Link,
        tar::EntryType::Char,
        tar::EntryType::Fifo,
    ];
    for (i, kind) in kinds.into_iter().enumerate() {
        let path = tmp.path().join(format!("{i}.tar.gz"));
        tar_of(&path, &rest, |t| tar_member(t, script, kind, &body));
        let done = read_all(&testkit::open(&path).unwrap());
        assert!(done.is_err(), "{kind:?}");
    }
    let linked = tmp.path().join("l.zip");
    zip_of(&linked, &rest, |z| {
        let options = zip::write::SimpleFileOptions::default();
        z.add_symlink(script, "away", options).unwrap();
    });
    assert!(read_all(&testkit::open(&linked).unwrap()).is_err());
    // names with dots or from the root are not the listed ones
    let names = [
        "../plugins/a/list.sh",
        "/plugins/a/list.sh",
        "x/../plugins/a/list.sh",
    ];
    for (i, name) in names.into_iter().enumerate() {
        let path = tmp.path().join(format!("d{i}.tar.gz"));
        tar_of(&path, &rest, |t| {
            tar_member(t, name, tar::EntryType::Regular, &body);
        });
        assert!(read_all(&testkit::open(&path).unwrap()).is_err(), "{name}");
    }
    let up = tmp.path().join("up.tar.gz");
    tar_of(&up, &under("../", &m), |_| {});
    assert!(testkit::open(&up).is_err());
}

#[test]
fn a_tar_member_twice_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1")]);
    for name in ["index.json", "plugins/a/list.sh"] {
        let again = m.iter().find(|x| x.0 == name).unwrap().clone();
        let path = tmp.path().join("t.tar.gz");
        tar_of(&path, &m, |t| {
            tar_member(t, name, tar::EntryType::Regular, &again.1);
        });
        let done = testkit::open(&path).and_then(|b| read_all(&b));
        assert!(done.is_err(), "{name}");
    }
}

#[test]
fn an_archive_over_the_limits_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = members(5, &[plugin("a", "1")]);
    m.push(("big".into(), vec![0; 100_000]));
    let zip = tmp.path().join("z.zip");
    zip_of(&zip, &m, |_| {});
    let tar = tmp.path().join("t.tar.gz");
    tar_of(&tar, &m, |_| {});
    let open = |path: &Path, bytes, entries| {
        let limits = Limits { bytes, entries };
        open_with(path, fake_verify, limits)
    };
    for path in [&zip, &tar] {
        let packed = fs::metadata(path).unwrap().len();
        assert!(open(path, 1 << 20, 100).is_ok(), "{path:?}");
        assert!(open(path, packed - 1, 100).is_err(), "the file: {path:?}");
        assert!(open(path, 1 << 20, 3).is_err(), "members: {path:?}");
    }
    assert!(open(&tar, 50_000, 100).is_err(), "what it unpacks to");
}

const ORDER: &str = "examples/plugins and the registry differ. In this order: \
     1. change the plugin in github.com/hunchulchoi/hdir_plugins, \
     2. let its CI sign the new index, \
     3. copy index.json and index.json.minisig of its branch `signed` to tests/fixtures/plugin-registry/. \
     A checkout that changed line ends fails this too: delete those two folders and check them out again.";

/// The real registry: its signed index and the bundled examples as its files.
/// This test is also the alarm that `examples/plugins` has drifted from the
/// registry. To change an example: change the plugin in
/// github.com/hunchulchoi/hdir_plugins first, let its CI sign, then copy the
/// new `index.json` and `.minisig` (branch `signed`) to
/// `tests/fixtures/plugin-registry/`.
#[test]
fn the_real_signature_and_hashes_over_the_bundled_examples() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = tempfile::tempdir().unwrap();
    let copy = |from: &str, to: &str| {
        let to = tmp.path().join(to);
        fs::create_dir_all(&to).unwrap();
        for f in fs::read_dir(repo.join(from)).unwrap() {
            let f = f.unwrap();
            fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    };
    copy("tests/fixtures/plugin-registry", "");
    let examples = [
        ("s3", "s3"),
        ("windows-s3", "s3-windows"),
        ("k8s-pods", "k8s-pods"),
        ("windows-services", "windows-services"),
    ];
    for (example, dir) in examples {
        let from = format!("examples/plugins/{example}");
        copy(&from, &format!("plugins/{dir}"));
    }
    let b = open(tmp.path()).unwrap_or_else(|why| panic!("{why}\n{ORDER}"));
    assert_eq!(b.index.serial, 2027010101);
    assert_eq!(b.index.warnings, Vec::<String>::new());
    // (the registry has more than hdir brings)
    let bundled = |dir: &str| examples.iter().any(|e| dir == format!("plugins/{}", e.1));
    let entries = b.index.entries.iter().filter(|e| bundled(&e.dir));
    assert_eq!(entries.clone().count(), examples.len());
    for entry in entries {
        let files = b
            .read(entry)
            .unwrap_or_else(|why| panic!("{}: {why}\n{ORDER}", entry.dir));
        assert_eq!(files.len(), entry.files.len(), "{}", entry.name);
        let there = fs::read_dir(tmp.path().join(&entry.dir)).unwrap().count();
        assert_eq!(there, files.len(), "{}: one too many\n{ORDER}", entry.dir);
    }
}

#[test]
fn a_file_that_is_not_as_signed_is_told_as_a_damaged_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let m = members(5, &[plugin("a", "1")]);
    let script = "plugins/a/list.sh";
    for extra in [&b"x"[..], &[b'x'; 100]] {
        let mut longer = m.clone();
        let file = longer.iter_mut().find(|x| x.0 == script).unwrap();
        file.1.extend_from_slice(extra);
        let dir = tmp.path().join(format!("d{}", extra.len()));
        write_folder(&dir, &longer);
        let zip = tmp.path().join(format!("{}.zip", extra.len()));
        zip_of(&zip, &longer, |_| {});
        let tar = tmp.path().join(format!("{}.tar.gz", extra.len()));
        tar_of(&tar, &longer, |_| {});
        for path in [dir, zip, tar] {
            let why = read_all(&testkit::open(&path).unwrap()).unwrap_err();
            assert!(why.contains("손상") && why.contains(script), "{why}");
        }
    }
}

/// `bytes` of the file at `path` that read `from` now read `to`.
fn patch(path: &Path, from: &[u8], to: &[u8]) {
    let mut bytes = fs::read(path).unwrap();
    let at: Vec<usize> = (0..=bytes.len() - from.len())
        .filter(|&i| bytes[i..].starts_with(from))
        .collect();
    assert!(!at.is_empty());
    for i in at {
        bytes[i..i + to.len()].copy_from_slice(to);
    }
    fs::write(path, bytes).unwrap();
}

/// The third cannot be read at all: nothing may get that far.
#[test]
fn a_second_folder_with_an_index_is_refused_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    for file in ["index.json", "index.json.minisig"] {
        let path = tmp.path().join(format!("{file}.zip"));
        let mut z = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (i, text) in ["one", "two", "MARK"].iter().enumerate() {
            z.start_file(format!("{i}/{file}"), stored).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        patch(&path, b"MARK", b"KRAM");
        let why = testkit::open(&path).unwrap_err();
        assert!(why.contains("둘 이상"), "{why}");
    }
}

#[test]
fn a_zip_that_unpacks_to_more_than_the_limit_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = members(5, &[plugin("a", "1")]);
    m.push(("big".into(), vec![0; 100_000]));
    let path = tmp.path().join("z.zip");
    zip_of(&path, &m, |_| {});
    let limits = Limits {
        bytes: 50_000,
        entries: 100,
    };
    assert!(fs::metadata(&path).unwrap().len() < limits.bytes);
    let why = open_with(&path, fake_verify, limits).unwrap_err();
    assert!(why.contains("너무 큼"), "{why}");
}

#[test]
fn a_zip_member_twice_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = members(5, &[plugin("a", "1")]);
    for name in ["index.json", "plugins/a/list.sh"] {
        let same = m.iter().find(|x| x.0 == name).unwrap().1.clone();
        let other = format!("{}_", &name[..name.len() - 1]);
        m.push((other.clone(), same));
        let path = tmp.path().join("t.zip");
        zip_of(&path, &m, |_| {});
        patch(&path, other.as_bytes(), name.as_bytes());
        let done = testkit::open(&path).and_then(|b| read_all(&b));
        assert!(done.is_err(), "{name}");
        m.pop();
    }
}

#[cfg(unix)]
#[test]
fn a_bundle_s_name_is_not_printed_raw() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a\u{1b}[31m.zip");
    fs::write(&path, "PK").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let why = testkit::open(&path).unwrap_err();
    assert!(!why.contains('\u{1b}'), "{why:?}");
}
