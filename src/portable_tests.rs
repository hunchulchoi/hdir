//! HDIR-506. The server is a fake, and the Downloads folder a temporary one.

use super::*;
use crate::update::tests::{Fake, Served};
use std::collections::BTreeMap;
use std::time::Instant;

pub const PLAIN: [(&str, &str); 7] = [
    ("hdir.exe", "the terminal program"),
    ("hdir-gui.exe", "the window"),
    ("shell/hdir.ps1", "# 셸 통합"),
    ("LICENSE", "MIT"),
    ("THIRD_PARTY_LICENSES.md", "themes"),
    ("README.md", "# hdir"),
    ("D2Coding-OFL.txt", "OFL"),
];

pub fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
    let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in files {
        w.start_file(*name, options).unwrap();
        w.write_all(text.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn hex(bytes: &[u8]) -> String {
    let mut sum = Sha256::new();
    sum.update(bytes);
    sum.finalize_hex()
}

/// The release of `version` has `zip`, with its sha256.
pub fn serve(fake: &Fake, version: &str, zip: Vec<u8>) {
    let (url, name) = (url_of(version), name_of(version));
    let sum = format!("{}  {name}\n", hex(&zip)).into_bytes();
    let mut files = fake.files.lock().unwrap();
    files.insert(format!("{url}.sha256"), Served::Whole(sum));
    files.insert(url, Served::Whole(zip));
    *fake.version.lock().unwrap() = Some(format!("hdir {version}\r\n"));
}

fn name_of(version: &str) -> String {
    format!("hdir-{version}-x86_64-pc-windows-msvc.zip")
}

pub fn url_of(version: &str) -> String {
    let name = name_of(version);
    format!("https://github.com/hunchulchoi/hdir/releases/download/v{version}/{name}")
}

/// Every file below `dir`, with its text.
pub fn tree(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let path = e.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_string_lossy();
            let name = name.replace('\\', "/");
            if path.is_dir() {
                out.insert(format!("{name}/"), String::new());
                dirs.push(path);
            } else {
                let text = std::fs::read(&path).unwrap();
                out.insert(name, String::from_utf8_lossy(&text).into_owned());
            }
        }
    }
    out
}

struct T {
    _dir: tempfile::TempDir,
    copy: NewCopy,
    fake: Arc<Fake>,
}

const FOLDER: &str = "hdir-0.1.3-x86_64-pc-windows-msvc";

/// A release 0.1.3 with `zip`, and an empty Downloads folder.
fn release(zip: Vec<u8>) -> T {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("받은 it's Downloads");
    std::fs::create_dir(&downloads).unwrap();
    let fake = Arc::new(Fake::default());
    serve(&fake, "0.1.3", zip);
    let copy = NewCopy {
        version: Version(0, 1, 3),
        downloads,
        record: Some(record_beside(&dir.path().join("캐시").join("update-check"))),
    };
    T {
        _dir: dir,
        copy,
        fake,
    }
}

impl T {
    fn get(&self) -> Result<Ready, Stop> {
        let report = get(&self.copy, &*self.fake, &Reins::default());
        assert_eq!(report.left, None);
        report.result
    }

    fn fails(&self) -> Why {
        match self.get() {
            Err(Stop::Failed(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    fn there(&self) -> BTreeMap<String, String> {
        tree(&self.copy.downloads)
    }

    fn requests(&self) -> usize {
        self.fake.curls()
    }

    /// A folder of that name that somebody else unpacked.
    fn by_hand(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = self.copy.folder().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }
}

#[test]
fn the_zip_is_unpacked_into_a_folder_of_its_name() {
    let t = release(zip_of(&PLAIN));
    let ready = t.get().unwrap();
    assert_eq!(ready.folder, t.copy.downloads.join(FOLDER));
    assert!(!ready.found);
    let mut want: BTreeMap<String, String> = PLAIN
        .iter()
        .map(|(name, text)| (format!("{FOLDER}/{name}"), (*text).to_string()))
        .collect();
    want.insert(format!("{FOLDER}/"), String::new());
    want.insert(format!("{FOLDER}/shell/"), String::new());
    // neither the zip nor the temporary folder stays
    assert_eq!(t.there(), want);
    assert_eq!(t.requests(), 2);
}

#[test]
fn no_request_names_a_folder_or_leaves_https() {
    let t = release(zip_of(&PLAIN));
    t.get().unwrap();
    let calls = t.fake.calls.lock().unwrap();
    let curls: Vec<_> = calls.iter().filter(|c| c[0] == "curl").collect();
    let url = url_of("0.1.3");
    for (call, url) in curls.iter().zip([format!("{url}.sha256"), url]) {
        let words: Vec<_> = call.iter().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(words[1], "-q", "no config of the user");
        assert_eq!(words[words.len() - 2..], ["--", url.as_str()]);
        for pair in [["--proto", "=https"], ["--proto-redir", "=https"]] {
            assert!(words.windows(2).any(|w| w == pair), "{words:?}");
        }
        assert!(words.contains(&"--fail") && words.contains(&"--max-time"));
        assert!(!words.iter().any(|w| w.contains("Downloads")), "{words:?}");
    }
}

#[test]
fn a_version_that_was_unpacked_is_found_without_a_download() {
    let t = release(zip_of(&PLAIN));
    let first = t.get().unwrap();
    let again = t.get().unwrap();
    assert_eq!((again.folder, again.found), (first.folder, true));
    assert_eq!(t.requests(), 2, "nothing was asked again");
}

#[test]
fn a_record_that_is_damaged_or_of_another_version_is_as_none() {
    let t = release(zip_of(&PLAIN));
    t.get().unwrap();
    let record = t.copy.record.clone().unwrap();
    let good = std::fs::read_to_string(&record).unwrap();
    let kept = |version| unpacked::sums(&record, version, &t.copy.folder());
    assert!(kept(Version(0, 1, 3)).is_some(), "{good}");
    assert_eq!(kept(Version(0, 1, 4)), None);
    let bad = [
        String::new(),
        "0.1.3".into(),
        good.replace("0.1.3", "0.1.2"),
        good.replacen(|c: char| c.is_ascii_hexdigit() && c > '9', "x", 1),
        good[..good.len() - 2].to_string(),
        format!("{} more", good.trim_end()),
        "\u{0}".repeat(400),
    ];
    for (i, text) in bad.iter().enumerate() {
        std::fs::write(&record, text).unwrap();
        assert_eq!(kept(Version(0, 1, 3)), None, "{text:?}");
        // the folder is compared with a download, and taken
        assert!(t.get().unwrap().found);
        assert_eq!(t.requests(), 4 + 2 * i, "{text:?}");
        assert!(kept(Version(0, 1, 3)).is_some());
    }
}

#[test]
fn a_folder_unpacked_by_hand_is_taken_when_its_programs_are_the_same() {
    let t = release(zip_of(&PLAIN));
    // (no other file counts, and none is written)
    let mine = [PLAIN[0], PLAIN[1], ("notes.txt", "mine")];
    t.by_hand(&mine);
    let before = t.there();
    let ready = t.get().unwrap();
    assert!(ready.found);
    assert_eq!((t.there(), t.requests()), (before, 2));
    // and is known from then on
    assert!(t.get().unwrap().found);
    assert_eq!(t.requests(), 2);
}

#[test]
fn a_folder_with_other_programs_is_in_the_way_and_stays_as_it_is() {
    let t = release(zip_of(&PLAIN));
    t.by_hand(&[PLAIN[0], ("hdir-gui.exe", "another window")]);
    let before = t.there();
    let why = t.fails();
    assert_eq!(why, Why::InTheWay(t.copy.folder()));
    assert!(why.text().contains(FOLDER), "{}", why.text());
    assert_eq!(t.there(), before);
    // no program of it was run
    let calls = t.fake.calls.lock().unwrap();
    let ran = calls.iter().filter(|c| c[0] != "curl");
    let folder = t.copy.folder();
    assert!(
        ran.map(|c| Path::new(&c[0]))
            .all(|p| !p.starts_with(&folder))
    );
}

#[test]
fn what_is_no_folder_of_hdir_is_in_the_way_before_any_download() {
    let missing = release(zip_of(&PLAIN));
    missing.by_hand(&PLAIN[..1]);
    let file = release(zip_of(&PLAIN));
    std::fs::write(file.copy.folder(), "a file").unwrap();
    for t in [missing, file] {
        let before = t.there();
        assert_eq!(t.fails(), Why::InTheWay(t.copy.folder()));
        assert_eq!((t.there(), t.requests()), (before, 0));
    }
}

#[cfg(unix)]
#[test]
fn a_link_of_that_name_is_in_the_way() {
    let t = release(zip_of(&PLAIN));
    let real = t.copy.downloads.join("real");
    std::fs::create_dir(&real).unwrap();
    for (name, text) in &PLAIN[..2] {
        std::fs::write(real.join(name), text).unwrap();
    }
    std::os::unix::fs::symlink(&real, t.copy.folder()).unwrap();
    assert_eq!(t.fails(), Why::InTheWay(t.copy.folder()));
}

#[test]
fn a_zip_that_is_not_what_the_release_says_is_deleted() {
    let t = release(zip_of(&PLAIN));
    let mut other = PLAIN;
    other[0].1 = "something else";
    let zip = Served::Whole(zip_of(&other));
    (t.fake.files.lock().unwrap()).insert(url_of("0.1.3"), zip);
    let why = t.fails();
    assert_eq!(why, Why::Mismatch);
    assert!(t.there().is_empty());
    // it says what was compared, and no more
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        crate::i18n::with_lang(lang, || {
            let text = why.text();
            assert!(text.contains("sha256"), "{text}");
            assert!(!text.contains("서명") && !text.contains("signature"));
        });
    }
}

#[test]
fn a_release_without_the_files_and_a_broken_connection_are_told_apart() {
    let sum = format!("{}.sha256", url_of("0.1.3"));
    for (url, served, want) in [
        (sum.clone(), None, Why::NotThere),
        (url_of("0.1.3"), None, Why::NotThere),
        (
            url_of("0.1.3"),
            Some(Served::Cut(vec![b'P'; 3000])),
            Why::NotReached,
        ),
        (
            sum.clone(),
            Some(Served::Whole(vec![b'0'; 5000])),
            Why::TooBig,
        ),
        (sum, Some(Served::Whole(b"<html>".to_vec())), Why::BadSum),
    ] {
        let t = release(zip_of(&PLAIN));
        {
            let mut files = t.fake.files.lock().unwrap();
            files.remove(&url);
            files.extend(served.map(|s| (url.clone(), s)));
        }
        assert_eq!(t.fails(), want, "{url}");
        assert!(t.there().is_empty(), "{url}");
    }
}

#[test]
fn the_sum_is_read_only_as_sha256sum_writes_it() {
    let sum = "0123456789abcdef".repeat(4);
    let name = "a.zip";
    let good = [
        format!("{sum}  a.zip\n"),
        format!("{sum} *a.zip\r\n"),
        format!("{}  a.zip", sum.to_uppercase()),
    ];
    for text in good {
        assert_eq!(parse_sum(text.as_bytes(), name), Some(sum.clone()));
    }
    let bad = [
        format!("{sum}  b.zip\n"),
        format!("{sum} a.zip\n"),
        format!("{sum}  a.zip\n{sum}  b.zip\n"),
        format!("{}  a.zip\n", &sum[1..]),
        format!("{}g  a.zip\n", &sum[1..]),
        sum.clone(),
        String::new(),
    ];
    for text in bad {
        assert_eq!(parse_sum(text.as_bytes(), name), None, "{text:?}");
    }
}

#[test]
fn a_download_that_is_cancelled_leaves_nothing() {
    let t = release(zip_of(&PLAIN));
    let stalls = Served::Stalls(vec![b'P'; 3000]);
    (t.fake.files.lock().unwrap()).insert(url_of("0.1.3"), stalls);
    let reins = Reins::default();
    let report = std::thread::scope(|s| {
        let worker = s.spawn(|| get(&t.copy, &*t.fake, &reins));
        let start = Instant::now();
        while reins.done.load(Ordering::Relaxed) < 3000 {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(t.there().len(), 2, "the folder and the zip");
        reins.cancel.store(true, Ordering::Relaxed);
        worker.join().unwrap()
    });
    assert_eq!(report.result, Err(Stop::Cancelled));
    assert_eq!(report.left, None);
    assert!(t.there().is_empty());
}

#[test]
fn a_stop_of_all_programs_is_a_cancel_too() {
    let t = release(zip_of(&PLAIN));
    t.fake.stop();
    assert_eq!(t.get(), Err(Stop::Cancelled));
    assert!(t.there().is_empty());
}

/// `zip` with each `from` in its names and headers replaced.
fn patched(mut zip: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut hits = 0;
    for at in 0..zip.len() - from.len() {
        if zip[at..].starts_with(from) {
            zip[at..at + to.len()].copy_from_slice(to);
            hits += 1;
        }
    }
    assert!(hits > 0);
    zip
}

fn with(more: &[(&str, &str)]) -> Vec<u8> {
    zip_of(&[&PLAIN[..], more].concat())
}

#[test]
fn a_zip_that_is_not_plain_is_refused_whole() {
    let link = {
        let options = zip::write::SimpleFileOptions::default();
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in PLAIN {
            w.start_file(name, options).unwrap();
            w.write_all(text.as_bytes()).unwrap();
        }
        w.add_symlink("link", "../elsewhere", options).unwrap();
        w.finish().unwrap().into_inner()
    };
    // the flag of a password, in both headers of the first file
    let mut locked = zip_of(&PLAIN);
    for (mark, flag) in [(b"PK\x03\x04", 6), (b"PK\x01\x02", 8)] {
        let at = locked.windows(4).position(|w| w == mark).unwrap();
        locked[at + flag] |= 1;
    }
    let many: Vec<(String, String)> = (0..MAX_ENTRIES)
        .map(|i| (format!("f{i}"), String::new()))
        .collect();
    let many: Vec<(&str, &str)> = (many.iter().map(|(a, b)| (a.as_str(), b.as_str()))).collect();
    let cases = [
        (
            "parent",
            patched(with(&[("aa/evil", "x")]), b"aa/evil", b"../evil"),
        ),
        (
            "root",
            patched(with(&[("aa/evil", "x")]), b"aa/evil", b"/a/evil"),
        ),
        (
            "drive",
            patched(with(&[("aa/evil", "x")]), b"aa/evil", b"C:/evil"),
        ),
        (
            "backslash",
            patched(with(&[("aa/evil", "x")]), b"aa/evil", b"..\\evil"),
        ),
        ("device", with(&[("NUL", "x")])),
        ("link", link),
        ("password", locked),
        (
            "twice",
            patched(with(&[("READXX.md", "x")]), b"READXX.md", b"README.md"),
        ),
        ("no window", zip_of(&[PLAIN[0], PLAIN[2]])),
        ("no program", zip_of(&PLAIN[1..])),
        (
            "in a folder",
            zip_of(&[("a/hdir.exe", "x"), ("a/hdir-gui.exe", "x")]),
        ),
        ("too many", with(&many)),
        ("damaged", {
            let zip = zip_of(&PLAIN);
            zip[..zip.len() / 2].to_vec()
        }),
        ("no zip", b"not a zip".to_vec()),
    ];
    for (what, zip) in cases {
        let t = release(zip);
        let why = t.fails();
        assert!(matches!(why, Why::BadZip(_)), "{what}: {why:?}");
        assert!(t.there().is_empty(), "{what}");
        assert!(!t.copy.record.as_deref().unwrap().exists(), "{what}");
        // nothing of it ran
        let calls = t.fake.calls.lock().unwrap();
        assert!(calls.iter().all(|c| c[0] == "curl"), "{what}");
    }
}

#[test]
fn a_file_of_a_later_release_is_left_out() {
    let t = release(with(&[
        ("NEW.txt", "x"),
        ("shell/hdir.fish", "x"),
        ("extra/tool.exe", "x"),
        ("shellx/a", "x"),
    ]));
    let folder = t.get().unwrap().folder;
    let names: Vec<String> = tree(&folder).into_keys().collect();
    let mut want: Vec<String> = PLAIN.iter().map(|(n, _)| (*n).to_string()).collect();
    want.push("shell/".into());
    want.sort();
    assert_eq!(names, want);
}

#[test]
fn a_program_that_is_not_that_version_is_not_put_there() {
    for (said, want) in [
        (Some("hdir 0.1.2\n"), Some(Version(0, 1, 2))),
        (Some("something"), None),
        (None, None),
    ] {
        let t = release(zip_of(&PLAIN));
        *t.fake.version.lock().unwrap() = said.map(String::from);
        assert_eq!(t.fails(), Why::OtherVersion(want));
        assert!(t.there().is_empty());
    }
}

#[test]
fn without_the_downloads_folder_it_says_which() {
    let t = release(zip_of(&PLAIN));
    std::fs::remove_dir(&t.copy.downloads).unwrap();
    let why = t.fails();
    assert!(why.text().contains("Downloads"), "{why:?}");
    assert_eq!(t.requests(), 0);
    assert!(!t.copy.downloads.exists(), "it is not made");
}

#[test]
fn the_same_program_goes_on() {
    let folder = Path::new("d");
    for (running, want) in [
        (Some("/x/hdir.exe"), "hdir.exe"),
        (Some("/x/HDIR-GUI.EXE"), "hdir-gui.exe"),
        (Some("/x/hdir-gui"), "hdir-gui.exe"),
        (None, "hdir.exe"),
    ] {
        assert_eq!(
            program_in(folder, running.map(Path::new)),
            folder.join(want)
        );
    }
}

/// A name that changes there would no longer be unpacked.
#[test]
fn the_files_are_those_that_the_release_script_packs() {
    let script = include_str!("../scripts/build-zip.ps1");
    for name in FILES {
        let name = name.rsplit('/').next().unwrap();
        assert!(script.contains(name), "{name}");
    }
    let quoted: Vec<&str> = script.split('\'').skip(1).step_by(2).collect();
    let packed = quoted
        .iter()
        .filter_map(|q| q.rsplit('\\').next())
        // (it is renamed)
        .filter(|n| *n != "OFL.txt")
        .filter(|n| {
            *n == "LICENSE"
                || [".md", ".exe", ".ps1", ".txt"]
                    .iter()
                    .any(|e| n.ends_with(e))
        });
    let mut seen = 0;
    for name in packed {
        let known = FILES.iter().any(|f| f.rsplit('/').next() == Some(name));
        assert!(known, "{name}");
        seen += 1;
    }
    assert!(seen >= FILES.len(), "{seen}");
    assert!(script.contains(TARGET));
}

#[test]
fn the_folder_can_only_be_put_where_there_is_none() {
    let t = tempfile::tempdir().unwrap();
    let (new, there) = (t.path().join("new"), t.path().join("there"));
    for dir in [&new, &there] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(there.join("mine"), "x").unwrap();
    let e = put(&new, &there).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    assert!(there.join("mine").exists() && new.exists());
}
