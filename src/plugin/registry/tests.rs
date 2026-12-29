use serde_json::{Value, json};

use super::*;

const HASH: &str = "735fef9a63d093a0536baf6ae264122a1728222e7726300993c1ced7625e5a7d";

fn file(path: &str) -> Value {
    json!({"path": path, "size": 3, "sha256": HASH, "exec": false})
}

fn entry(name: &str) -> Value {
    json!({
        "name": name, "os": ["linux", "macos"], "version": "1.2.3", "plugin_api": 1,
        "title": "T", "about": {"ko": "설명", "en": "about"}, "needs": ["aws"],
        "dir": "plugins/x", "files": [file("plugin.toml")], "withdrawn": null,
    })
}

fn index(plugins: Vec<Value>) -> Vec<u8> {
    let v = json!({"format": 1, "serial": 7, "plugins": plugins, "later": {"a": 1}});
    serde_json::to_vec(&v).unwrap()
}

fn one(change: impl FnOnce(&mut Value)) -> Index {
    let mut e = entry("a");
    change(&mut e);
    parse(&index(vec![e, entry("good")])).unwrap()
}

fn names(i: &Index) -> Vec<&str> {
    i.entries.iter().map(|e| e.name.as_str()).collect()
}

const HDIR: Version = Version(0, 1, 48);

#[test]
fn an_entry_is_read_and_unknown_keys_are_ignored() {
    let i = one(|e| e["new_key"] = json!([1]));
    assert_eq!(i.serial, 7);
    assert_eq!(i.warnings, Vec::<String>::new());
    let a = &i.entries[0];
    assert_eq!((a.name.as_str(), a.title.as_str()), ("a", "T"));
    assert_eq!(
        (a.about_ko.as_str(), a.about_en.as_str()),
        ("설명", "about")
    );
    assert_eq!(a.version, Version(1, 2, 3));
    assert_eq!(a.needs, ["aws"]);
    assert_eq!(a.hashes()["plugin.toml"], HASH);
}

#[test]
fn an_index_that_is_not_understood_is_refused_whole() {
    for bad in [
        &b"not json"[..],
        b"[]",
        br#"{"serial": 1, "plugins": []}"#,
        br#"{"format": 0, "serial": 1, "plugins": []}"#,
        br#"{"format": 1, "plugins": []}"#,
        br#"{"format": 1, "serial": 18446744073709551615, "plugins": []}"#,
        br#"{"format": 1, "serial": 1}"#,
    ] {
        assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
    let newer = parse(br#"{"format": 2, "serial": 1, "plugins": []}"#).unwrap_err();
    assert!(newer.contains("hdir"), "{newer}");
    let mut long = index(vec![]);
    long.resize(MAX_INDEX_BYTES as usize + 1, b' ');
    assert!(parse(&long).is_err());
}

#[test]
fn a_bad_entry_is_left_out_with_a_warning_and_the_rest_stays() {
    let changes: &[(&str, Value)] = &[
        ("name", json!("A")),
        ("name", json!("-a")),
        ("name", json!("a-")),
        ("name", json!("a b")),
        ("name", json!("../a")),
        ("name", json!("con")),
        ("name", json!("com1")),
        ("name", json!("a".repeat(41))),
        ("name", json!(1)),
        ("os", json!("linux")),
        ("os", json!([])),
        ("version", json!("1.0")),
        ("version", json!(null)),
        ("plugin_api", json!("1")),
        ("min_hdir", json!("x")),
        ("withdrawn", json!(true)),
        ("dir", json!("../x")),
        ("dir", json!("/x")),
        ("dir", json!("a\\b")),
        ("files", json!([])),
        ("files", json!([file("other.sh")])),
    ];
    for (key, value) in changes {
        let i = one(|e| e[*key] = value.clone());
        assert_eq!(names(&i), ["good"], "{key} = {value}");
        assert_eq!(i.warnings.len(), 1, "{key} = {value}");
    }
}

#[test]
fn paths_that_a_system_could_read_otherwise_are_refused() {
    for good in [
        "a",
        "a.sh",
        "A_b-1.ps1",
        "lib/a.sh",
        "a/b/c",
        ".env",
        "console",
    ] {
        assert!(valid_path(good), "{good}");
    }
    let long = "a".repeat(65);
    for bad in [
        "",
        "/a",
        "a/",
        "a//b",
        ".",
        "..",
        "a/..",
        "./a",
        "a/b/c/d",
        "a b",
        "한글",
        "a'b",
        "a\\b",
        "c:a",
        "a\nb",
        "a.",
        "CON",
        "con.txt",
        "lib/NUL.sh",
        "aux",
        "PRN.a.b",
        "com1",
        "LPT9.x",
        "run.bat",
        "run.CMD",
        &long,
    ] {
        assert!(!valid_path(bad), "{bad:?}");
    }
}

#[test]
fn the_file_list_has_limits_and_no_two_names_that_differ_in_case() {
    let lists = [
        vec![file("plugin.toml"), file("a"), file("A")],
        vec![file("plugin.toml"), file("lib/a"), file("Lib/b")],
        vec![file("plugin.toml"), file("a"), file("a")],
        vec![file("plugin.toml"), file("a"), file("a/b")],
        vec![file("plugin.toml"), file("x.bat")],
        std::iter::once(file("plugin.toml"))
            .chain((0..MAX_FILES).map(|i| file(&format!("f{i}"))))
            .collect(),
    ];
    for files in lists {
        let i = one(|e| e["files"] = json!(files));
        assert_eq!(names(&i), ["good"], "{files:?}");
    }
    let sized = |size: u64, n: usize| {
        let mut files = vec![file("plugin.toml")];
        files.extend((0..n).map(|i| {
            let mut f = file(&format!("f{i}"));
            f["size"] = json!(size);
            f
        }));
        one(|e| e["files"] = json!(files))
    };
    assert_eq!(sized(MAX_FILE_BYTES, 3).entries.len(), 2);
    assert_eq!(sized(MAX_FILE_BYTES + 1, 1).entries.len(), 1);
    assert_eq!(sized(MAX_FILE_BYTES, 4).entries.len(), 1, "4 MiB in all");
    for hash in ["", "xyz", &HASH.to_uppercase(), &HASH[1..]] {
        let i = one(|e| e["files"][0]["sha256"] = json!(hash));
        assert_eq!(names(&i), ["good"], "{hash}");
    }
}

#[test]
fn texts_lose_their_control_characters() {
    let evil = "a\u{1b}]0;x\u{7}b\u{1b}[2Jc\u{202e}d\r\ne";
    let i = one(|e| {
        e["title"] = json!(evil);
        e["about"] = json!({"ko": evil, "en": evil});
        e["needs"] = json!([evil]);
        e["withdrawn"] = json!(evil);
    });
    let a = &i.entries[0];
    for text in [
        &a.title,
        &a.about_ko,
        &a.about_en,
        &a.needs[0],
        a.withdrawn.as_ref().unwrap(),
    ] {
        let bad = |c: char| c.is_control() || c == '\u{202e}';
        assert!(!text.chars().any(bad), "{text:?}");
        assert!(text.starts_with('a'), "{text:?}");
    }
    let bad = one(|e| e["name"] = json!(evil));
    assert!(
        !bad.warnings[0].chars().any(char::is_control),
        "{:?}",
        bad.warnings
    );
}

#[test]
fn the_entries_of_this_system_and_a_name_twice_gives_none() {
    let on = |name: &str, os: &[&str]| {
        let mut e = entry(name);
        e["os"] = json!(os);
        e
    };
    let i = parse(&index(vec![
        on("s3", &["linux", "macos"]),
        on("s3", &["windows"]),
        on("two", &["linux"]),
        on("two", &["linux", "windows"]),
    ]))
    .unwrap();
    let pick = |os: &str| {
        let (found, warnings) = i.for_os(os);
        let names: Vec<_> = found.iter().map(|e| e.name.clone()).collect();
        (names, warnings.len())
    };
    let s = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(pick("linux"), (s(&["s3"]), 1));
    assert_eq!(pick("macos"), (s(&["s3"]), 0));
    assert_eq!(pick("windows"), (s(&["s3", "two"]), 0));
    assert_eq!(pick("freebsd"), (s(&[]), 0));
}

#[test]
fn the_status_of_an_entry() {
    let base = one(|_| {}).entries[0].clone();
    let record = |serial: u64, hashes: BTreeMap<String, String>| Record {
        name: "a".into(),
        source: SOURCE.into(),
        version: "1.0.0".into(),
        serial,
        files: hashes,
    };
    let same = record(7, base.hashes());
    let old = record(6, BTreeMap::from([("plugin.toml".into(), "0".repeat(64))]));
    let newer = record(8, old.files.clone());
    let installed = |record, edited| Here::Installed { record, edited };
    let st = |e: &Entry, here: Here<'_>| status(e, 7, HDIR, here);
    assert_eq!(st(&base, Here::Absent), Status::NotInstalled);
    assert_eq!(st(&base, Here::Own), Status::Own);
    assert_eq!(st(&base, installed(&same, false)), Status::Installed);
    assert_eq!(st(&base, installed(&old, false)), Status::Update);
    assert_eq!(st(&base, installed(&old, true)), Status::Edited);
    // an older index is no update
    assert_eq!(st(&base, installed(&newer, false)), Status::Installed);
    let mut gone = base.clone();
    gone.withdrawn = Some("why".into());
    assert_eq!(st(&gone, Here::Absent), Status::Withdrawn);
    assert_eq!(st(&gone, installed(&same, false)), Status::Withdrawn);
    let changes: [fn(&mut Entry); 2] = [
        |e| e.min_hdir = Some(Version(0, 1, 49)),
        |e| e.plugin_api = 2,
    ];
    for change in changes {
        let mut later = base.clone();
        change(&mut later);
        assert!(later.needs_newer(HDIR));
        assert_eq!(st(&later, Here::Absent), Status::NeedsNewer);
        assert_eq!(st(&later, installed(&old, false)), Status::NeedsNewer);
        assert_eq!(st(&later, installed(&same, false)), Status::Installed);
    }
    let mut now = base.clone();
    now.min_hdir = Some(HDIR);
    assert!(!now.needs_newer(HDIR));
}
