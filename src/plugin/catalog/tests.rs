use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::plugin::testkit::{Fake, FakeWeb, members, plugin, source};
use crate::plugin::{find, install};
use crate::update::Ended;

const NOW: u64 = 1_000_000_000;

struct Env {
    tmp: tempfile::TempDir,
    config: PathBuf,
    web: Arc<FakeWeb>,
    source: Source,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("설정 x's");
    let web = Arc::new(FakeWeb::default());
    let source = source(&web);
    Env {
        tmp,
        config,
        web,
        source,
    }
}

impl Env {
    fn serve(&self, serial: u64, plugins: &[Fake]) {
        self.web.serve(members(serial, plugins));
    }

    fn fails(&self) -> NetFails {
        NetFails::new(Some(self.tmp.path().join("net-fails")), false)
    }

    fn look(&self, trigger: Trigger, now: u64) -> Looked {
        look(
            &self.source,
            &self.config,
            false,
            trigger,
            &self.fails(),
            now,
        )
    }

    fn apply(&self, order: &Order) -> Applied {
        apply(&self.source, &self.config, false, order, &self.fails(), NOW)
    }

    fn listing(&self) -> Listing {
        let found = find::find(&self.config);
        listing(&self.source, &self.config, &found)
    }

    fn row(&self, name: &str) -> Row {
        let rows = self.listing().rows;
        rows.into_iter().find(|r| r.name == name).unwrap()
    }

    fn install(&self, name: &str) -> Applied {
        let hashes = self.row(name).hashes;
        self.apply(&Order {
            name: name.into(),
            install: Some(hashes),
            overwrite: false,
        })
    }

    fn update(&self, name: &str, overwrite: bool) -> Applied {
        self.apply(&Order {
            name: name.into(),
            install: None,
            overwrite,
        })
    }
}

#[test]
fn a_failed_look_is_tried_again_after_15_minutes_doubling_to_a_day() {
    let waits: Vec<u64> = (1..=9).map(wait_after).collect();
    let m = 60;
    assert_eq!(
        waits,
        [
            15 * m,
            30 * m,
            60 * m,
            120 * m,
            240 * m,
            480 * m,
            960 * m,
            DAY,
            DAY
        ]
    );
    assert_eq!(wait_after(u32::MAX), DAY);
}

#[test]
fn when_a_look_is_due() {
    let good = State {
        checked: NOW,
        tried: NOW,
        ..State::default()
    };
    assert_eq!(next_due(&good), NOW + DAY);
    for (trigger, at, is) in [
        (Trigger::Daily, NOW + DAY - 1, false),
        (Trigger::Daily, NOW + DAY, true),
        (Trigger::Open, NOW + FRESH - 1, false),
        (Trigger::Open, NOW + FRESH, true),
        (Trigger::Press, NOW, true),
        // the clock went back
        (Trigger::Daily, NOW - 1, true),
    ] {
        assert_eq!(due(&good, trigger, at), is, "{trigger:?} {at}");
    }
    let bad = State {
        tried: NOW,
        fails: 2,
        ..good.clone()
    };
    assert_eq!(next_due(&bad), NOW + 2 * RETRY);
    for trigger in [Trigger::Daily, Trigger::Open] {
        assert!(!due(&bad, trigger, NOW + 2 * RETRY - 1));
        assert!(due(&bad, trigger, NOW + 2 * RETRY));
    }
    assert!(due(&State::default(), Trigger::Daily, NOW), "never looked");
}

#[test]
fn a_look_keeps_the_signed_index_and_the_next_one_waits_a_day() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    let looked = e.look(Trigger::Daily, NOW);
    assert_eq!(looked.tried, Some(Ok(())));
    assert_eq!(looked.next_due, NOW + DAY);
    assert_eq!(e.web.asked().len(), 2);
    let looked = e.look(Trigger::Daily, NOW + 60);
    assert_eq!((looked.tried, looked.next_due), (None, NOW + DAY));
    assert_eq!(e.web.asked().len(), 2, "not asked again");
    assert_eq!(e.row("a").mark, Some(Mark::Is(Status::NotInstalled)));
    assert_eq!(e.listing().checked, NOW);
}

#[test]
fn a_failed_look_keeps_the_last_index_and_says_why() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    e.web.fail(Some(Ended::Code(Some(6))));
    let looked = e.look(Trigger::Press, NOW + 100);
    assert!(
        matches!(&looked.tried, Some(Err(why)) if why.contains("curl 6")),
        "{looked:?}"
    );
    assert_eq!(looked.next_due, NOW + 100 + RETRY);
    let l = e.listing();
    assert_eq!(l.checked, NOW);
    assert!(l.why.unwrap().contains("curl 6"));
    assert_eq!(l.rows.len(), 1, "what was kept is shown");
    let looked = e.look(Trigger::Press, NOW + 200);
    assert_eq!(looked.next_due, NOW + 200 + 2 * RETRY);
    e.web.fail(None);
    e.look(Trigger::Press, NOW + 300);
    assert_eq!(e.listing().why, None);
}

#[test]
fn in_the_offline_mode_a_look_and_an_install_ask_nothing() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    for trigger in [Trigger::Daily, Trigger::Open, Trigger::Press] {
        let looked = look(&e.source, &e.config, true, trigger, &e.fails(), NOW);
        assert_eq!(looked.tried, None, "{trigger:?}");
    }
    for install in [Some(BTreeMap::new()), None] {
        let order = Order {
            name: "a".into(),
            install,
            overwrite: false,
        };
        let done = apply(&e.source, &e.config, true, &order, &e.fails(), NOW);
        assert!(
            matches!(&done, Applied::Failed(why) if why.contains("오프라인")),
            "{done:?}"
        );
    }
    assert_eq!(e.web.asked(), Vec::<String>::new());
    assert!(!e.config.exists());
}

#[test]
fn net_fails_hears_of_failures_and_only_hdirs_own_looks_offer() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.web.fail(Some(Ended::Code(Some(6))));
    assert!(!e.look(Trigger::Daily, NOW).offer, "one is not enough");
    assert!(
        !e.look(Trigger::Press, NOW + 3600).offer,
        "r hands nothing on"
    );
    assert!(e.fails().should_offer(NOW + 3600), "but it was recorded");
    assert!(e.look(Trigger::Open, NOW + 9 * DAY).offer);
    // the kept answer is no success: nothing asked, nothing recorded
    e.look(Trigger::Daily, NOW + 9 * DAY + 1);
    assert!(e.fails().should_offer(NOW + 9 * DAY));
    // an answer that is wrong is still an answer
    e.web.fail(None);
    e.web.put("index.json.minisig", b"nonsense");
    e.look(Trigger::Press, NOW + 10 * DAY);
    assert!(!e.fails().should_offer(NOW + 10 * DAY));
}

#[test]
fn install_fetches_anew_and_nothing_is_run_or_allowed() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    let done = e.install("a");
    assert!(
        matches!(&done, Applied::Installed { name, version, .. } if name == "a" && version == "1.0.0"),
        "{done:?}"
    );
    assert!(e.config.join("plugins/a/list.sh").is_file());
    assert!(!e.config.join("plugin-approvals.toml").exists());
    let row = e.row("a");
    assert_eq!(row.mark, Some(Mark::Is(Status::Installed)));
    assert_eq!(row.installed.as_deref(), Some("1.0.0"));
    assert!(row.dir.is_some());
}

#[test]
fn what_is_installed_is_what_was_asked_about() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    let hashes = e.row("a").hashes;
    e.serve(6, &[plugin("a", "other")]);
    let done = e.apply(&Order {
        name: "a".into(),
        install: Some(hashes),
        overwrite: false,
    });
    assert!(
        matches!(&done, Applied::Failed(why) if why.contains("바뀜")),
        "{done:?}"
    );
    assert!(!e.config.join("plugins/a").exists());
    // and the window now has the newer one
    assert_ne!(e.row("a").hashes, BTreeMap::new());
    assert!(matches!(e.install("a"), Applied::Installed { .. }));
}

#[test]
fn an_edited_plugin_is_asked_about_before_it_is_written_over() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    e.install("a");
    e.serve(6, &[plugin("a", "2")]);
    e.look(Trigger::Press, NOW + 1);
    assert_eq!(e.row("a").mark, Some(Mark::Is(Status::Update)));
    // edited after the row was shown
    let script = e.config.join("plugins/a/list.sh");
    fs::write(&script, "mine").unwrap();
    let done = e.update("a", false);
    assert_eq!(
        done,
        Applied::Edited {
            name: "a".into(),
            files: vec!["list.sh".into()]
        }
    );
    assert_eq!(fs::read_to_string(&script).unwrap(), "mine");
    assert!(matches!(e.update("a", true), Applied::Updated { .. }));
    assert!(fs::read_to_string(&script).unwrap().contains("echo 2"));
    assert!(!e.config.join("plugin-approvals.toml").exists());
    assert_eq!(e.update("a", false), Applied::Current("a".into()));
}

#[test]
fn a_hash_that_differs_leaves_the_plugin_and_counts_as_an_answer() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    e.install("a");
    let before = fs::read(e.config.join("plugins/a/list.sh")).unwrap();
    e.serve(6, &[plugin("a", "2")]);
    e.web.put("plugins/a/list.sh", &before);
    e.fails()
        .failed(crate::net_fails::Failure::NoAnswer, NOW - DAY);
    e.fails()
        .failed(crate::net_fails::Failure::NoAnswer, NOW - 100);
    let done = e.update("a", false);
    assert!(
        matches!(&done, Applied::Failed(why) if why.contains("몇 분 뒤 다시")),
        "{done:?}"
    );
    assert_eq!(
        fs::read(e.config.join("plugins/a/list.sh")).unwrap(),
        before
    );
    assert!(!e.fails().should_offer(NOW));
}

#[test]
fn every_status_has_its_row() {
    let e = env();
    let with = |name, extra| {
        let mut p = plugin(name, "1");
        p.extra = extra;
        p
    };
    e.serve(
        5,
        &[
            plugin("there", "1"),
            plugin("free", "1"),
            plugin("mine", "1"),
            with("gone", json!({"withdrawn": "leaks"})),
            with("newer", json!({"min_hdir": "99.0.0"})),
            with("elsewhere", json!({"os": ["windows"]})),
            with("far", json!({"os": ["windows"]})),
        ],
    );
    e.look(Trigger::Press, NOW);
    e.install("there");
    for name in ["mine", "elsewhere", "hand"] {
        let dir = e.config.join("plugins").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plugin.toml"),
            "api = 1\ntitle = \"t\"\nlist = [\"ls\"]\n",
        )
        .unwrap();
    }
    let mark = |name: &str| e.row(name).mark;
    assert_eq!(mark("there"), Some(Mark::Is(Status::Installed)));
    assert_eq!(mark("free"), Some(Mark::Is(Status::NotInstalled)));
    assert_eq!(mark("mine"), Some(Mark::Is(Status::Own)));
    assert_eq!(mark("hand"), Some(Mark::Is(Status::Own)));
    assert_eq!(mark("gone"), Some(Mark::Is(Status::Withdrawn)));
    assert_eq!(e.row("gone").withdrawn.as_deref(), Some("leaks"));
    assert_eq!(mark("newer"), Some(Mark::Is(Status::NeedsNewer)));
    assert_eq!(mark("elsewhere"), Some(Mark::NotForOs));
    // one for another system that is not here is not shown
    assert!(!e.listing().rows.iter().any(|r| r.name == "far"));
}

#[test]
fn without_an_index_only_what_was_installed_has_a_status() {
    let e = env();
    let dir = e.config.join("plugins/hand");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("plugin.toml"),
        "api = 1\ntitle = \"t\"\nlist = [\"ls\"]\n",
    )
    .unwrap();
    assert_eq!(e.row("hand").mark, None);
    let found = find::find(&e.config);
    assert_eq!(plain(&found).len(), 1);
    assert_eq!(plain(&found)[0].title, "t");
    assert!(install::records(&e.config).unwrap().is_empty());
}

#[test]
fn a_kept_index_that_was_tampered_with_is_not_shown() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    fs::write(e.config.join("plugin-cache/index.json"), "{}").unwrap();
    assert!(e.listing().rows.is_empty());
}

#[test]
fn a_withdrawn_installed_plugin_is_named_by_the_look() {
    let e = env();
    e.serve(5, &[plugin("a", "1")]);
    e.look(Trigger::Press, NOW);
    e.install("a");
    let mut gone = plugin("a", "1");
    gone.extra = json!({"withdrawn": "leaks"});
    e.serve(6, &[gone]);
    assert_eq!(e.look(Trigger::Press, NOW + 1).withdrawn, ["a"]);
}

#[test]
fn hdir_looks_by_itself_unless_told_not_to_or_a_build() {
    use std::ffi::OsStr;
    let installed = Path::new("/usr/local/bin/hdir");
    let built = Path::new("/home/a/hdir/target/debug/hdir");
    assert!(looks_by_itself(None, Some(installed)));
    assert!(!looks_by_itself(Some(OsStr::new("1")), Some(installed)));
    assert!(!looks_by_itself(None, Some(built)));
}
