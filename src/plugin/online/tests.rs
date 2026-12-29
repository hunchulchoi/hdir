use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::plugin::install;
use crate::plugin::registry::{SOURCE, Status};
use crate::plugin::testkit::{FakeWeb, fake_verify, members, plugin};
use crate::update::Version;

const HDIR: Version = Version(0, 1, 48);

struct Env {
    _tmp: tempfile::TempDir,
    config: PathBuf,
    web: Arc<FakeWeb>,
}

impl Env {
    fn new(serial: u64, text: &str) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("설정 x's");
        let web = Arc::new(FakeWeb::default());
        web.serve(members(serial, &[plugin("a", text)]));
        Env {
            _tmp: tmp,
            config,
            web,
        }
    }

    fn open(&self, offline: bool) -> Result<Bundle, OpenError> {
        let web: Arc<dyn Fetch> = self.web.clone();
        open(&web, &self.config, offline, fake_verify).map(|o| o.bundle)
    }
}

#[test]
fn curl_asks_over_https_only_with_no_config_a_time_and_a_size_limit() {
    let url = format!("{SIGNED_URL}plugins/a/list.sh");
    let argv: Vec<String> = curl_argv(&url, 1234)
        .into_iter()
        .map(|a| a.into_string().unwrap())
        .collect();
    assert_eq!(&argv[..2], ["curl", "-q"]);
    let pair = |a: &str, b: &str| argv.windows(2).any(|w| w[0] == a && w[1] == b);
    assert!(pair("--proto", "=https"));
    assert!(pair("--proto-redir", "=https"));
    assert!(pair("--max-filesize", "1234"));
    assert!(pair("--max-time", "30"));
    assert!(pair("--max-redirs", "3"));
    assert!(pair("--user-agent", "hdir"));
    assert_eq!(&argv[argv.len() - 2..], ["--", url.as_str()]);
    assert!(SIGNED_URL.starts_with("https://"));
    // 0 is no limit to curl
    assert!(
        curl_argv(&url, 0)
            .windows(2)
            .any(|w| w[0] == "--max-filesize" && w[1] == "1")
    );
}

/// What [`Web`] runs, without running it.
#[derive(Default)]
struct Ran(std::sync::Mutex<Vec<(Vec<OsString>, usize)>>);

impl System for Ran {
    fn run(&self, argv: &[OsString], limit: usize) -> Result<Vec<u8>, Ended> {
        self.0.lock().unwrap().push((argv.to_vec(), limit));
        Ok(b"ok".to_vec())
    }

    fn stream(
        &self,
        _: &[OsString],
        _: std::time::Duration,
        _: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), Ended> {
        Err(Ended::NotStarted)
    }
}

#[test]
fn the_web_asks_under_the_signed_branch_and_reads_no_more_than_the_cap() {
    let ran = Arc::new(Ran::default());
    let web = Web::new(ran.clone());
    assert_eq!(web.get("index.json", 77), Ok(b"ok".to_vec()));
    let calls = ran.0.lock().unwrap();
    assert_eq!(calls[0].1, 77);
    assert_eq!(
        calls[0].0,
        curl_argv(&format!("{SIGNED_URL}index.json"), 77)
    );
}

#[test]
fn the_index_and_its_signature_are_asked_and_the_files_only_when_wanted() {
    let e = Env::new(5, "1");
    let bundle = e.open(false).unwrap();
    assert_eq!(bundle.index.serial, 5);
    assert_eq!(e.web.asked(), ["index.json", "index.json.minisig"]);
    let (entries, _) = bundle.index.for_os("linux");
    install::install(&e.config, &bundle, entries[0], HDIR).unwrap();
    assert_eq!(
        e.web.asked()[2..],
        ["plugins/a/plugin.toml", "plugins/a/list.sh"]
    );
    assert!(e.config.join("plugins/a/list.sh").is_file());
    // nothing is allowed by installing
    assert!(!e.config.join("plugin-approvals.toml").exists());
}

#[test]
fn in_the_offline_mode_nothing_is_asked() {
    let e = Env::new(5, "1");
    let err = e.open(true).unwrap_err();
    assert!(err.why.contains("오프라인 모드"), "{}", err.why);
    assert_eq!(err.failure, Failure::Unknown);
    assert_eq!(e.web.asked(), Vec::<String>::new());
}

#[test]
fn an_index_older_than_one_seen_is_not_used() {
    let e = Env::new(9, "1");
    let newer = e.open(false).unwrap();
    install::remember(&e.config, SOURCE, &newer.index).unwrap();
    // the same is fine
    assert!(e.open(false).is_ok());
    let before = fs::read(install::seen_file(&e.config)).unwrap();
    e.web.serve(members(8, &[plugin("a", "0")]));
    let err = e.open(false).unwrap_err();
    assert!(
        err.why.contains('8') && err.why.contains('9'),
        "{}",
        err.why
    );
    assert_eq!(err.failure, Failure::Answered);
    assert_eq!(fs::read(install::seen_file(&e.config)).unwrap(), before);
}

#[test]
fn a_signature_that_does_not_match_gives_nothing_and_may_be_the_cache() {
    let e = Env::new(5, "1");
    e.web.put("index.json.minisig", b"nonsense");
    let err = e.open(false).unwrap_err();
    assert!(err.why.contains("bad signature"), "{}", err.why);
    assert!(err.why.contains("몇 분 뒤 다시"), "{}", err.why);
    assert_eq!(err.failure, Failure::Answered);
    // another one's serial
    e.web.put("index.json.minisig", b"6");
    let err = e.open(false).unwrap_err();
    assert!(err.why.contains("몇 분 뒤 다시"), "{}", err.why);
    assert!(!e.config.exists());
}

#[test]
fn an_index_that_is_too_long_is_not_taken() {
    let e = Env::new(5, "1");
    e.web.put("index.json", &vec![b' '; 1024 * 1024 + 1]);
    let err = e.open(false).unwrap_err();
    assert_eq!(err.failure, Failure::Answered);
    assert_eq!(e.web.asked(), ["index.json"]);
}

#[test]
fn why_nothing_came_is_said_and_classed() {
    let e = Env::new(5, "1");
    for (ended, word, failure) in [
        (Ended::Code(Some(6)), "curl 6", Failure::NoAnswer),
        (Ended::Code(Some(22)), "HTTP", Failure::Answered),
        (Ended::NotStarted, "curl", Failure::Unknown),
        (Ended::Late, "index.json", Failure::NoAnswer),
    ] {
        e.web.fail(Some(ended));
        let err = e.open(false).unwrap_err();
        assert!(err.why.contains(word), "{word} in {}", err.why);
        assert_eq!(err.failure, failure, "{ended:?}");
    }
}

#[test]
fn a_file_that_is_not_the_indexes_leaves_the_installed_plugin_alone() {
    let e = Env::new(5, "1");
    let first = e.open(false).unwrap();
    let (entries, _) = first.index.for_os("linux");
    install::install(&e.config, &first, entries[0], HDIR).unwrap();
    let script = e.config.join("plugins/a/list.sh");
    let installed = fs::read(&script).unwrap();
    let records = fs::read(install::records_file(&e.config)).unwrap();
    let old_script = installed.clone();

    // the index is new, a file still the old one; then one longer than said,
    // then one that is gone
    for stale in [
        Some(old_script.clone()),
        Some([old_script.clone(), vec![b'x'; 100]].concat()),
        None,
    ] {
        e.web.serve(members(6, &[plugin("a", "2")]));
        match &stale {
            Some(bytes) => e.web.put("plugins/a/list.sh", bytes),
            None => e.web.remove("plugins/a/list.sh"),
        }
        let next = e.open(false).unwrap();
        let (entries, _) = next.index.for_os("linux");
        let err = install::update(&e.config, &next, entries[0], HDIR, false).unwrap_err();
        assert!(err.contains("저장소가 바뀌는 중"), "{err}");
        assert!(err.contains("몇 분 뒤 다시"), "{err}");
        assert!(!err.contains("손상"), "{err}");
        assert_eq!(fs::read(&script).unwrap(), installed);
        assert_eq!(fs::read(install::records_file(&e.config)).unwrap(), records);
        let left: Vec<_> = fs::read_dir(e.config.join("plugin-staging"))
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(left, [".lock"]);
    }
    let records = install::records(&e.config).unwrap();
    let here = install::here(&e.config, &records, "a");
    assert_eq!(
        crate::plugin::registry::status(entries[0], 5, HDIR, here),
        Status::Installed
    );
}

/// What curl says when hdir closes the pipe at the size: it sent no length.
struct Closed;

impl System for Closed {
    fn run(&self, _: &[OsString], _: usize) -> Result<Vec<u8>, Ended> {
        Err(Ended::Code(Some(23)))
    }

    fn stream(
        &self,
        _: &[OsString],
        _: std::time::Duration,
        _: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), Ended> {
        Err(Ended::NotStarted)
    }
}

#[test]
fn a_file_cut_at_its_size_without_a_length_is_too_long() {
    let web = Web::new(Arc::new(Closed));
    assert_eq!(web.get("index.json", 77), Err(Ended::TooLong));
}
