use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;
use crate::i18n::{Lang, with_lang};
use crate::startup::{Prepared, UserDirs, prepare_with};

const TOML: &str = r#"api = 1
title = "파드 목록"
list = ["./list 한글.sh", "-n", "{dir}"]
[[actions]]
key = "d"
title = "삭제"
run = ["./list 한글.sh", "rm", "--", "{id}"]
show = "quiet"
[[actions]]
key = "r"
title = "예약"
run = ["sh", "other.sh", "{id}"]
show = "view"
"#;

/// Were it run, it would leave a file behind.
const SCRIPT: &str = "#!/bin/sh\n: > ran\n";

fn plugin(toml: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plugins/pods");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.toml"), toml).unwrap();
    #[cfg(unix)]
    crate::testutil::write_script(&dir.join("list 한글.sh"), SCRIPT);
    #[cfg(not(unix))]
    fs::write(dir.join("list 한글.sh"), SCRIPT).unwrap();
    fs::write(dir.join("other.sh"), SCRIPT).unwrap();
    (tmp, dir)
}

fn everything(root: &Path) -> BTreeSet<PathBuf> {
    let mut all = BTreeSet::new();
    for entry in fs::read_dir(root).unwrap().flatten() {
        if entry.path().is_dir() {
            all.extend(everything(&entry.path()));
        }
        all.insert(entry.path());
    }
    all
}

fn said(dir: &Path) -> (String, bool) {
    with_lang(Lang::Ko, || {
        let report = check(dir);
        (report.text, report.ok)
    })
}

#[cfg(unix)]
#[test]
fn it_names_what_is_read_and_starts_and_writes_nothing() {
    let (tmp, dir) = plugin(TOML);
    let before = everything(tmp.path());
    let (text, ok) = said(&dir);
    assert!(ok, "{text}");
    for want in [
        "파드 목록",
        "plugin.toml",
        "list 한글.sh",
        "other.sh",
        "list: \"./list 한글.sh\" -n {dir}",
        "삭제: \"./list 한글.sh\" rm -- {id}",
        "예약: sh other.sh {id}",
        // the reserved key
        "키 r는 hdir가 씀",
        "quiet",
        "view",
    ] {
        assert!(text.contains(want), "{want}:\n{text}");
    }
    assert_eq!(everything(tmp.path()), before);
}

#[test]
fn a_manifest_that_cannot_be_used_fails_with_why() {
    let (_tmp, dir) = plugin("api = 2\n");
    let (text, ok) = said(&dir);
    assert!(!ok && text.contains("api = 1"), "{text}");
    let (text, ok) = said(&dir.join("없는 '폴더'"));
    assert!(!ok && text.contains("plugin.toml"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_file_others_can_write_fails() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, dir) = plugin(TOML);
    let file = dir.join("other.sh");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    let (text, ok) = said(&dir);
    assert!(!ok && text.contains("chmod go-w"), "{text}");
}

#[cfg(unix)]
#[test]
fn control_characters_are_taken_out_of_what_is_printed() {
    let toml = TOML.replace("파드 목록", "a\\u001b]0;evil\\u0007b\\u202ec");
    let (_tmp, dir) = plugin(&toml);
    let (text, _) = said(&dir);
    let odd = |c: char| (c.is_control() && c != '\n') || c == '\u{202e}';
    assert!(!text.chars().any(odd), "{text:?}");
    assert!(!text.contains("evil"), "{text:?}");
}

#[test]
fn the_command_line_checks_a_folder_and_exits_by_the_result() {
    let (tmp, dir) = plugin(TOML);
    let cfg = tmp.path().join("cfg");
    fs::create_dir(&cfg).unwrap();
    let code = |folder: &Path| {
        let args = ["plugin".into(), "check".into(), folder.as_os_str().into()];
        let user = UserDirs {
            config: Some(cfg.clone()),
            ..UserDirs::default()
        };
        // (a terminal is asked for, and is not needed)
        match prepare_with(args, true, None, user) {
            Prepared::Exit(code, _) => code,
            Prepared::Run(_) => panic!("ran"),
        }
    };
    assert_eq!(code(&tmp.path().join("no")), 1);
    if cfg!(unix) {
        assert_eq!(code(&dir), 0);
    }
    assert_eq!(everything(&cfg), BTreeSet::new(), "nothing allowed");
    assert!(!dir.join("ran").exists());
}

#[test]
fn the_readme_names_the_keys_and_its_smallest_plugin_is_one() {
    // (git may have given it Windows line ends)
    let readme = crate::BUNDLED_README.replace("\r\n", "\n");
    let from = readme.find("\n## 플러그인 (시험판)").expect("the section");
    let section = &readme[from + 1..];
    let section = &section[..section.find("\n## ").unwrap_or(section.len())];
    for want in [r"`\` `x` `+`", "hdir plugin check", "docs/plugins.md"] {
        assert!(section.contains(want), "{want}");
    }
    let toml = section.split("```toml\n").nth(1).expect("an example");
    let toml = toml.split("```").next().unwrap();
    let (_, warnings) = crate::plugin::manifest::parse(toml).unwrap();
    assert_eq!(warnings, Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn a_full_path_outside_the_folder_is_warned_about() {
    let (tmp, dir) = plugin(TOML);
    let shared = tmp.path().join("shared 'x'.sh");
    fs::write(&shared, "x").unwrap();
    let word = toml::Value::String(shared.to_str().unwrap().into());
    let toml = format!("api = 1\ntitle = \"p\"\nlist = [\"sh\", {word}]\n");
    fs::write(dir.join("plugin.toml"), toml).unwrap();
    let (text, ok) = said(&dir);
    assert!(ok, "{text}");
    let want = "경고: 폴더 밖의 파일이라 바뀌어도 알지 못함";
    assert!(text.contains(want) && text.contains("x'.sh"), "{text}");
}

#[test]
fn it_says_whether_the_plugin_has_places() {
    let (_tmp, dir) = plugin(TOML);
    assert!(said(&dir).0.contains("곳(places): 없음"));
    let toml = TOML.replace("list =", "places = true\nlist =");
    let toml = toml.replace("\"{dir}\"]", "\"{at}\", \"{dir}\"]");
    let (_tmp, dir) = plugin(&toml);
    let text = said(&dir).0;
    assert!(text.contains("곳(places): 있음"), "{text}");
    assert!(text.contains("-n {at} {dir}"), "{text}");
}

/// HDIR-550: what the user will be asked for, and the variable of each.
#[test]
fn the_fields_of_an_action_are_named_with_their_variables() {
    let form = r#"[[actions.fields]]
name = "how"
label = "방법"
choices = ["GET", "POST"]
[[actions.fields]]
name = "url"
label = "주소"
required = true
[[actions.fields]]
name = "body"
label = "본문"
lines = 4
"#;
    let (_tmp, dir) = plugin(&format!("{TOML}{form}"));
    let report = with_lang(Lang::Ko, || check(&dir));
    for line in [
        "입력 칸: 방법 · HDIR_FIELD_HOW · GET, POST",
        "입력 칸: 주소 · HDIR_FIELD_URL · 한 줄 · 필수",
        "입력 칸: 본문 · HDIR_FIELD_BODY · 여러 줄",
    ] {
        assert!(report.text.contains(line), "{line}\n{}", report.text);
    }
}
