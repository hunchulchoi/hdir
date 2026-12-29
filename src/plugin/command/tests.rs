use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::plugin::testkit::{self, Fake, FakeWeb, fake_verify, members, plugin, write_folder};

const HDIR: Version = Version(0, 1, 48);

struct Env {
    tmp: tempfile::TempDir,
    config: PathBuf,
    web: Arc<FakeWeb>,
    offline: bool,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    Env {
        tmp,
        config,
        web: Arc::default(),
        offline: false,
    }
}

impl Env {
    fn bundle(&self, serial: u64, plugins: &[Fake]) -> PathBuf {
        let dir = self.tmp.path().join(format!("묶음 {serial}'s"));
        write_folder(&dir, &members(serial, plugins));
        dir
    }

    fn run(&self, command: Repo) -> Output {
        let with = With {
            os: "linux",
            hdir: HDIR,
            open: testkit::open,
            verify: fake_verify,
            offline: self.offline,
            web: self.web.clone(),
        };
        run_with(&command, Some(&self.config), &with)
    }

    fn search(&self, from: &Path, word: Option<&str>) -> Output {
        self.run(Repo::Search {
            from: Some(from.into()),
            word: word.map(Into::into),
        })
    }

    fn install(&self, from: &Path, name: &str) -> Output {
        self.run(Repo::Install {
            from: Some(from.into()),
            name: name.into(),
        })
    }

    fn update(&self, from: &Path, name: Option<&str>, overwrite: bool) -> Output {
        self.run(Repo::Update {
            from: Some(from.into()),
            name: name.map(Into::into),
            overwrite,
        })
    }
}

fn said(o: &Output, words: &[&str]) {
    let all = format!("{}{}", o.out, o.err);
    for w in words {
        assert!(all.contains(w), "{w:?} in {all}");
    }
}

fn search_online(word: Option<&str>) -> Repo {
    Repo::Search {
        from: None,
        word: word.map(Into::into),
    }
}

fn install_online(name: &str) -> Repo {
    Repo::Install {
        from: None,
        name: name.into(),
    }
}

fn update_online(name: Option<&str>) -> Repo {
    Repo::Update {
        from: None,
        name: name.map(Into::into),
        overwrite: false,
    }
}

#[test]
fn without_from_the_registry_is_searched_installed_and_updated_from_the_web() {
    let e = env();
    e.web.serve(members(5, &[plugin("a", "1")]));
    let o = e.run(search_online(None));
    assert_eq!(o.code, 0, "{}", o.err);
    said(
        &o,
        &[
            "serial 5",
            "Title a",
            "설치 안 됨",
            crate::plugin::online::SIGNED_URL,
        ],
    );
    assert_eq!(e.web.asked().len(), 2, "the index and its signature");
    let o = e.run(install_online("a"));
    assert_eq!(o.code, 0, "{}", o.err);
    said(
        &o,
        &["github.com/hunchulchoi/hdir_plugins", "serial 5", "1.0.0"],
    );
    assert_eq!(e.web.asked().len(), 6, "and the two files");
    assert!(!e.config.join("plugin-approvals.toml").exists());
    let o = e.run(update_online(None));
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["이미 최신"]);
    assert_eq!(e.web.asked().len(), 8, "no file again");
    e.web.serve(members(6, &[plugin("a", "2")]));
    let o = e.run(update_online(Some("a")));
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["업데이트함", "serial 6"]);
    assert!(!e.config.join("plugin-approvals.toml").exists());
    e.web.serve(members(5, &[plugin("a", "1")]));
    let o = e.run(update_online(None));
    assert_eq!(o.code, 1);
    said(&o, &["오래"]);
}

#[test]
fn an_edited_plugin_is_not_written_over_from_the_web() {
    let e = env();
    e.web.serve(members(5, &[plugin("a", "1")]));
    assert_eq!(e.run(install_online("a")).code, 0);
    let script = e.config.join("plugins/a/list.sh");
    fs::write(&script, "mine").unwrap();
    e.web.serve(members(6, &[plugin("a", "2")]));
    let asked = e.web.asked().len();
    let o = e.run(update_online(Some("a")));
    assert_eq!(o.code, 1);
    said(&o, &["--overwrite-edited"]);
    assert_eq!(e.web.asked().len(), asked + 2, "no file for a refusal");
    assert_eq!(fs::read_to_string(script).unwrap(), "mine");
}

#[test]
fn a_hash_that_differs_online_says_to_try_again() {
    let e = env();
    e.web.serve(members(5, &[plugin("a", "1")]));
    e.web.put("plugins/a/list.sh", b"#!/bin/sh\necho 9\n");
    let o = e.run(install_online("a"));
    assert_eq!(o.code, 1);
    said(&o, &["저장소가 바뀌는 중", "몇 분 뒤 다시"]);
    assert!(!e.config.join("plugins/a").exists());
}

#[test]
fn in_the_offline_mode_no_request_is_made_and_a_local_bundle_still_installs() {
    let mut e = env();
    e.offline = true;
    e.web.serve(members(5, &[plugin("a", "1")]));
    for command in [
        search_online(None),
        install_online("a"),
        update_online(None),
    ] {
        let o = e.run(command);
        assert_eq!(o.code, 1);
        said(&o, &["오프라인 모드", "--from"]);
    }
    assert!(!e.config.exists());
    let from = e.bundle(5, &[plugin("a", "1")]);
    assert_eq!(e.search(&from, None).code, 0);
    assert_eq!(e.install(&from, "a").code, 0);
    assert_eq!(e.update(&from, None, false).code, 0);
    assert_eq!(e.web.asked(), Vec::<String>::new());
}

/// Read as the app reads it: a doubtful setting is offline.
#[test]
fn the_offline_mode_of_the_config_file_counts_for_the_command() {
    let e = env();
    fs::create_dir_all(&e.config).unwrap();
    let file = e.config.join("config.toml");
    let offline = || With::real(Some(&e.config)).offline;
    assert!(!offline());
    for text in [
        "offline_mode = true\n",
        "offline_mode = \"yes\"\n",
        "offline_mode = true\n[",
    ] {
        fs::write(&file, text).unwrap();
        assert!(offline(), "{text:?}");
    }
}

#[test]
fn search_shows_source_serial_version_and_status() {
    let e = env();
    let mut hidden = plugin("win", "1");
    hidden.extra = json!({"os": ["windows"]});
    let plugins = [plugin("alpha", "1"), plugin("beta", "1"), hidden];
    let from = e.bundle(2026122901, &plugins);
    let o = e.search(&from, None);
    assert_eq!(o.code, 0, "{}", o.err);
    said(
        &o,
        &["github.com/hunchulchoi/hdir_plugins", "2026122901", "1.0.0"],
    );
    said(&o, &["alpha", "beta", "Title alpha", "설치 안 됨"]);
    assert!(!o.out.contains("Title win"), "{}", o.out);
    let o = e.search(&from, Some("ALPH"));
    assert!(o.out.contains("alpha"), "{}", o.out);
    assert!(!o.out.contains("beta"), "{}", o.out);
    assert_eq!(e.install(&from, "alpha").code, 0);
    said(&e.search(&from, None), &["설치됨"]);
}

#[test]
fn install_and_update_say_what_and_from_where() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1")]);
    let o = e.install(&from, "a");
    assert_eq!(o.code, 0, "{}", o.err);
    said(
        &o,
        &["github.com/hunchulchoi/hdir_plugins", "serial 5", "1.0.0"],
    );
    assert_eq!(e.install(&from, "a").code, 1, "it is there");
    said(&e.install(&from, "../a"), &["../a"]);
    assert_eq!(e.install(&from, "nope").code, 1);
    let next = e.bundle(6, &[plugin("a", "2")]);
    let script = e.config.join("plugins/a/list.sh");
    fs::write(&script, "mine").unwrap();
    let o = e.update(&next, Some("a"), false);
    assert_eq!(o.code, 1);
    said(&o, &["--overwrite-edited", "list.sh"]);
    let o = e.update(&next, Some("a"), true);
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["serial 6", "1.0.0"]);
    assert_eq!(e.update(&next, Some("nope"), false).code, 1);
}

#[test]
fn update_without_a_name_goes_over_those_that_were_installed() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1"), plugin("b", "1")]);
    let o = e.update(&from, None, false);
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(e.install(&from, "a").code, 0);
    assert_eq!(e.install(&from, "b").code, 0);
    fs::write(e.config.join("plugins/a/list.sh"), "mine").unwrap();
    let next = e.bundle(6, &[plugin("a", "2"), plugin("b", "2")]);
    let o = e.update(&next, None, false);
    assert_eq!(o.code, 1, "one was not updated");
    said(&o, &["--overwrite-edited"]);
    let b = fs::read_to_string(e.config.join("plugins/b/list.sh")).unwrap();
    assert!(b.contains("echo 2"), "the other was");
}

#[test]
fn an_older_bundle_is_told_and_installs_and_withdrawn_is_named() {
    let e = env();
    let new = e.bundle(2026122901, &[plugin("a", "1")]);
    assert_eq!(e.search(&new, None).code, 0);
    let mut gone = plugin("c", "1");
    gone.extra = json!({"withdrawn": "it\u{1b}[31m leaks"});
    let old = e.bundle(2026120100, &[plugin("b", "1"), gone]);
    let o = e.install(&old, "b");
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["2026-12-01", "오래됨"]);
    let o = e.search(&old, None);
    said(&o, &["철회됨", "it leaks"]);
    assert!(!o.out.contains('\u{1b}'), "{:?}", o.out);
    let o = e.install(&old, "c");
    assert_eq!(o.code, 1);
    said(&o, &["it leaks"]);
}

#[test]
fn a_bundle_that_cannot_be_read_is_an_error() {
    let e = env();
    let o = e.search(&e.tmp.path().join("gone"), None);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("gone"), "{}", o.err);
    assert!(!e.config.exists());
}

/// The bundles of these tests are signed with a bare number, which only the
/// tests' own check takes.
#[test]
fn the_command_as_it_is_run_checks_the_real_signature() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1")]);
    let install = Repo::Install {
        from: Some(from),
        name: "a".into(),
    };
    let o = run(&install, Some(&e.config));
    assert_eq!(o.code, 1);
    said(&o, &["서명"]);
    assert!(!e.config.exists());
}

#[test]
fn an_installed_plugin_that_was_withdrawn_is_told_of_on_update() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1")]);
    assert_eq!(e.install(&from, "a").code, 0);
    let mut gone = plugin("a", "1");
    gone.extra = json!({"withdrawn": "leaks"});
    let next = e.bundle(6, &[gone]);
    said(&e.update(&next, None, false), &["철회됨", "leaks"]);
}

#[test]
fn a_plugin_whose_folder_is_gone_is_told_once_and_forgotten() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1"), plugin("b", "1")]);
    assert_eq!(e.install(&from, "a").code, 0);
    assert_eq!(e.install(&from, "b").code, 0);
    fs::remove_dir_all(e.config.join("plugins/a")).unwrap();
    fs::remove_dir_all(e.config.join("plugins/b")).unwrap();
    // (a has kept data of its own)
    let data = e.config.join("plugin-data").join("a");
    fs::create_dir_all(&data).unwrap();
    let o = e.update(&from, None, false);
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["a: ", "기록에서 지움"]);
    let told = |name: &str| {
        let line = o.err.lines().find(|l| l.contains(&format!("{name}: ")));
        line.unwrap_or_else(|| panic!("{}", o.err)).to_string()
    };
    let left = escaped(&data.to_string_lossy());
    assert!(told("a").contains(&left), "{}", o.err);
    assert!(!told("b").contains("plugin-data"), "{}", o.err);
    let o = e.update(&from, None, false);
    assert!(!o.err.contains("기록에서 지움"), "{}", o.err);
    assert_eq!(e.update(&from, Some("a"), false).code, 1);
}

#[test]
fn a_folder_that_cannot_be_put_back_is_told_of_once() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1")]);
    assert_eq!(e.install(&from, "a").code, 0);
    let aside = e.config.join("plugin-staging/a.old");
    fs::rename(e.config.join("plugins/a"), &aside).unwrap();
    fs::remove_file(aside.join("list.sh")).unwrap();
    let o = e.update(&from, None, false);
    said(&o, &["a: ", "되돌리지 않고 지움", "다시 install"]);
    assert!(!e.config.join("plugins/a").exists());
    let o = e.update(&from, None, false);
    assert!(!o.err.contains("되돌리지 않고 지움"), "{}", o.err);
}

#[test]
fn install_records_that_cannot_be_read_stop_the_command_and_are_named() {
    let e = env();
    let from = e.bundle(5, &[plugin("a", "1")]);
    fs::create_dir_all(&e.config).unwrap();
    fs::write(e.config.join("plugin-installs.toml"), "[[plugin]\n").unwrap();
    for o in [e.install(&from, "a"), e.update(&from, None, false)] {
        assert_eq!(o.code, 1);
        said(&o, &["plugin-installs.toml"]);
    }
}

/// An older bundle than one seen is told of: it goes forward from what is
/// installed, never back, and brings nothing back that was withdrawn since.
#[test]
fn an_older_bundle_than_seen_goes_forward_only_and_brings_nothing_back() {
    let e = env();
    let mut gone = plugin("b", "1");
    gone.extra = json!({"withdrawn": "leaks"});
    let first = e.bundle(5, &[plugin("a", "1"), plugin("b", "1")]);
    let newest = e.bundle(10, &[plugin("a", "3"), gone]);
    let between = e.bundle(7, &[plugin("a", "2"), plugin("b", "1")]);
    let older = e.bundle(6, &[plugin("a", "0")]);
    assert_eq!(e.install(&first, "a").code, 0);
    assert_eq!(e.search(&newest, None).code, 0);
    let o = e.search(&between, None);
    said(
        &o,
        &["설치한 것보다 오래된 것으로는 바꾸지 않", "업데이트 있음"],
    );
    said(&o, &["[철회됨]", "leaks"]);
    assert_eq!(e.install(&between, "b").code, 1);
    let o = e.update(&between, Some("a"), false);
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["오래됨"]);
    assert_eq!(e.update(&older, Some("a"), false).code, 1);
}

#[test]
fn a_search_online_keeps_the_list_for_the_window() {
    let e = env();
    e.web.serve(members(5, &[plugin("a", "1")]));
    assert_eq!(e.run(search_online(None)).code, 0);
    assert!(e.config.join("plugin-cache/signed-index").is_file());
}

#[test]
fn remove_says_where_things_are_and_needs_no_network() {
    let mut e = env();
    let from = e.bundle(5, &[plugin("a", "1"), plugin("b", "1")]);
    assert_eq!(e.install(&from, "a").code, 0);
    assert_eq!(e.install(&from, "b").code, 0);
    e.offline = true;
    let data = e.config.join("plugin-data/a");
    fs::create_dir_all(&data).unwrap();
    let remove_it =
        |name: &str, with_data| super::remove(name.as_ref(), with_data, Some(&e.config));
    let o = remove_it("a", false);
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    said(&o, &["제거함: a", "자료 폴더는 남아", "plugin-data"]);
    assert!(!e.config.join("plugins/a").exists() && data.is_dir());
    fs::write(e.config.join("plugins/b/list.sh"), "mine").unwrap();
    let o = remove_it("b", true);
    assert_eq!(o.code, 0, "{}", o.err);
    said(&o, &["지우지 않고", "removed-b-"]);
    let o = remove_it("a", true);
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    said(&o, &["자료 폴더를 지움", "plugin-data"]);
    assert!(!o.out.contains("제거함") && !data.exists(), "{}", o.out);
    // (a file in its place is not deleted: it was asked for and not done)
    fs::write(&data, "mine").unwrap();
    let o = remove_it("a", true);
    assert_eq!(o.code, 1, "{}", o.err);
    assert!(data.is_file());
    fs::remove_file(&data).unwrap();
    for name in ["a", "..", "a/b", ""] {
        let o = remove_it(name, true);
        assert_eq!(o.code, 1, "{name:?}");
        assert!(o.out.is_empty() && !o.err.is_empty(), "{name:?}");
    }
    assert_eq!(super::remove("a".as_ref(), false, None).code, 1);
    assert!(e.web.asked().is_empty());
}

#[test]
fn root_in_a_users_folder_searches_but_does_not_install_or_update() {
    let e = env();
    e.web.serve(members(5, &[plugin("a", "1")]));
    let from = e.bundle(5, &[plugin("a", "1")]);
    let _root = crate::plugin::root::pretend(&e.config);
    for command in [search_online(None), search_online(Some("a"))] {
        let o = e.run(command);
        assert_eq!(o.code, 0, "{}", o.err);
        said(&o, &["serial 5"]);
    }
    assert_eq!(e.search(&from, None).code, 0);
    let asked = e.web.asked().len();
    for o in [
        e.run(install_online("a")),
        e.run(update_online(None)),
        e.install(&from, "a"),
        remove("a".as_ref(), false, Some(&e.config)),
    ] {
        assert_eq!(o.code, 1, "{}", o.out);
        said(&o, &["sudo 없이"]);
    }
    assert_eq!(e.web.asked().len(), asked, "nothing was fetched");
    assert!(!e.config.exists());
}
