//! HDIR-268: the version check. Nothing here uses the network or a package
//! manager, and every state file is in a temporary folder.

use super::*;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Instant;

/// Answers by program name and records what was asked.
#[derive(Default)]
pub struct Fake {
    pub calls: Mutex<Vec<Vec<OsString>>>,
    /// curl's answer; `None`: it fails.
    pub body: Mutex<Option<Vec<u8>>>,
    /// The answer about what is new, asked for on its own; `None`: it fails.
    pub changes: Mutex<Option<String>>,
    pub asked_changes: std::sync::atomic::AtomicUsize,
    /// How curl ends without one; `None`: the name of the server is not found.
    pub ended: Mutex<Option<Ended>>,
    pub dpkg: Option<String>,
    pub rpm: Option<String>,
    /// What `<program> --version` prints; `None`: it cannot be run.
    pub version: Mutex<Option<String>>,
    pub stopped: std::sync::atomic::AtomicBool,
    /// curl waits until `stop`, or this long.
    pub hang: Option<Duration>,
    /// What [`System::stream`] gives for an address; any other is not there.
    pub files: Mutex<std::collections::HashMap<String, Served>>,
}

/// How a download goes.
#[derive(Clone)]
pub enum Served {
    Whole(Vec<u8>),
    /// These bytes, and then nothing for as long as anybody waits.
    Stalls(Vec<u8>),
    /// These bytes, and then the connection ends.
    Cut(Vec<u8>),
}

impl Fake {
    pub fn answering(body: &str) -> Arc<Fake> {
        Arc::new(Fake {
            body: Mutex::new(Some(body.as_bytes().to_vec())),
            ..Fake::default()
        })
    }

    pub fn curls(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a[0] == "curl")
            .count()
    }
}

impl System for Fake {
    fn run(&self, argv: &[OsString], _: usize) -> Result<Vec<u8>, Ended> {
        if argv.last().is_some_and(|a| a == crate::changes::URL) {
            self.asked_changes.fetch_add(1, SeqCst);
            let answer = self.changes.lock().unwrap().clone();
            return answer.map(String::into_bytes).ok_or(Ended::Code(Some(22)));
        }
        self.calls.lock().unwrap().push(argv.to_vec());
        let not_run = Ended::NotStarted;
        if argv.get(1).is_some_and(|a| a == "--version") {
            let version = self.version.lock().unwrap().clone();
            return version.map(String::into_bytes).ok_or(not_run);
        }
        match argv[0].to_str().unwrap() {
            "curl" => {
                if let Some(limit) = self.hang {
                    let start = Instant::now();
                    while start.elapsed() < limit
                        && !self.stopped.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    let stopped = self.stopped.load(std::sync::atomic::Ordering::SeqCst);
                    return Err(if stopped { Ended::Stopped } else { Ended::Late });
                }
                let ended = self.ended.lock().unwrap().unwrap_or(Ended::Code(Some(6)));
                self.body.lock().unwrap().clone().ok_or(ended)
            }
            "dpkg-query" => self.dpkg.clone().map(String::into_bytes).ok_or(not_run),
            "rpm" => self.rpm.clone().map(String::into_bytes).ok_or(not_run),
            other => panic!("unexpected program {other}"),
        }
    }

    fn stream(
        &self,
        argv: &[OsString],
        _: Duration,
        take: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), Ended> {
        self.calls.lock().unwrap().push(argv.to_vec());
        let url = argv.last().unwrap().to_str().unwrap();
        let served = self.files.lock().unwrap().get(url).cloned();
        let (Served::Whole(bytes) | Served::Stalls(bytes) | Served::Cut(bytes)) =
            served.as_ref().ok_or(Ended::Code(Some(22)))?;
        let stopped = || self.stopped.load(std::sync::atomic::Ordering::SeqCst);
        for piece in bytes.chunks(500) {
            if stopped() || !take(piece) {
                return Err(Ended::Stopped);
            }
        }
        if let Some(Served::Cut(_)) = served {
            return Err(Ended::Code(Some(18)));
        }
        if let Some(Served::Stalls(_)) = served {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(60) {
                if stopped() || !take(&[]) {
                    return Err(Ended::Stopped);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            return Err(Ended::Late);
        }
        Ok(())
    }

    fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn resume(&self) {
        self.stopped
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// An installation at `exe` (not on disk), running 0.1.1.
pub fn env(dir: &Path, fake: Arc<Fake>, exe: &str) -> Env {
    Env {
        system: fake,
        exe: Some(PathBuf::from(exe)),
        cargo_bin: Some(PathBuf::from("/home/me/.cargo/bin")),
        brew_prefixes: Vec::new(),
        state: Some(dir.join("상태 'x'").join("update-check")),
        current: Version(0, 1, 1),
        windows: false,
        linux: true,
        root: false,
        off: false,
        home: dir.to_path_buf(),
        downloads: None,
        own_changes: "",
    }
}

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

#[test]
fn only_a_strict_three_number_version_is_accepted() {
    assert_eq!(Version::parse("0.1.3"), Some(Version(0, 1, 3)));
    assert_eq!(Version::parse("10.20.300"), Some(Version(10, 20, 300)));
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        " 1.2.3",
        "1.2.3 ",
        "1.2.3-rc1",
        "+1.2.3",
        "1..3",
        "1.2.1234567",
        "１.2.3",
        "1.2.3\n",
        "1.2.3; rm -rf /",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn versions_compare_as_numbers() {
    assert!(v("0.1.10") > v("0.1.9"));
    assert!(v("0.10.0") > v("0.9.9"));
    assert!(v("1.0.0") > v("0.99.99"));
    assert_eq!(v("0.1.03").to_string(), "0.1.3");
}

#[test]
fn the_site_answer_is_one_plain_line() {
    for good in ["0.1.3", "0.1.3\n", "0.1.3\r\n"] {
        assert_eq!(Source::Site.parse(good.as_bytes()), Some(v("0.1.3")));
    }
    for bad in [
        "0.1.3\n\n",
        "0.1.3\nx",
        "<html>0.1.3</html>",
        "\x1b[2J0.1.3",
    ] {
        assert_eq!(Source::Site.parse(bad.as_bytes()), None, "{bad:?}");
    }
    assert_eq!(Source::Site.parse(&[0xff, 0xfe]), None);
}

#[test]
fn the_formula_version_is_the_tag_of_its_url() {
    let formula = "class Hdir < Formula\n  homepage \"https://x/tags/v9.9.9.tar.gz\"\n  \
        url \"https://github.com/hunchulchoi/hdir/archive/refs/tags/v0.1.2.tar.gz\"\n  \
        sha256 \"abc\"\nend\n";
    assert_eq!(Source::Formula.parse(formula.as_bytes()), Some(v("0.1.2")));
    for bad in [
        "url \"https://x/tags/v1.2.3$(id).tar.gz\"",
        "url \"https://x/tags/main.tar.gz\"",
        "# url none",
    ] {
        assert_eq!(Source::Formula.parse(bad.as_bytes()), None, "{bad}");
    }
}

/// The folder of the package in winget-pkgs, as the API of GitHub lists it.
const WINGET_LIST: &str = r#"[{"name":".validation","type":"file"},
    {"name":"0.1.2","type":"dir"},{"name":"0.1.10","type":"dir"},
    {"name":"0.1.9","type":"dir"},{"name":"9.9.9","type":"file"},
    {"name":"9.9.9; calc","type":"dir"}]"#;

#[test]
fn the_winget_version_is_the_newest_folder_of_the_package() {
    let parse = |s: &str| Source::Winget.parse(s.as_bytes());
    assert_eq!(parse(WINGET_LIST), Some(v("0.1.10")));
    for bad in ["", "[]", r#"{"message":"Not Found"}"#, "0.1.3", "[1, null]"] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}

#[test]
fn curl_asks_over_https_only_with_no_config_and_nothing_about_the_user() {
    let a: Vec<String> = curl_argv(Source::Site)
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&a[..2], ["curl", "-q"]);
    let has = |flag: &str, val: &str| a.windows(2).any(|w| w[0] == flag && w[1] == val);
    assert!(has("--proto", "=https") && has("--proto-redir", "=https"));
    assert!(has("--max-time", "10") && has("--max-filesize", "65536"));
    assert!(has("--user-agent", "hdir"));
    assert_eq!(&a[a.len() - 2..], ["--", SITE_URL]);
    assert!(!a.iter().any(|s| s.contains(crate::VERSION)));
    // a package with many versions has a long list
    let long = curl_argv(Source::Winget);
    assert!(
        long.windows(2)
            .any(|w| w[0] == "--max-filesize" && w[1] == "1048576")
    );
    for url in [
        SITE_URL,
        FORMULA_URL,
        GUI_FORMULA_URL,
        WINGET_URL,
        RELEASES_URL,
    ] {
        assert!(url.starts_with("https://"));
    }
}

#[test]
fn the_path_tells_homebrew_cargo_and_a_build() {
    let cargo = Path::new("/home/me/.cargo/bin");
    let at = |p: &str| installed_by_path(Path::new(p), Some(cargo));
    assert_eq!(
        at("/opt/homebrew/Cellar/hdir/0.1.1/bin/hdir"),
        Some(Installed::Brew { gui: false })
    );
    assert_eq!(
        at("/home/me/.cargo/bin/hdir"),
        Some(Installed::Cargo { gui: false })
    );
    assert_eq!(at("/x/한글 'q'/target/debug/hdir"), Some(Installed::Dev));
    assert_eq!(at("/x/target/debug/deps/hdir-1a2b"), Some(Installed::Dev));
    assert_eq!(
        at("/x/target/aarch64-apple-darwin/release/hdir"),
        Some(Installed::Dev)
    );
    assert_eq!(at("/usr/bin/hdir"), None);
    assert_eq!(at("/home/me/target/hdir"), None);
}

#[test]
fn the_path_tells_winget() {
    let at = |p: &str| installed_by_path(Path::new(p), None);
    let source = "Microsoft.Winget.Source_8wekyb3d8bbwe";
    for good in [
        format!(
            "/Users/한 글/AppData/Local/Microsoft/WinGet/Packages/hunchulchoi.hdir_{source}/hdir.exe"
        ),
        format!("/Program Files/WinGet/Packages/hunchulchoi.hdir_{source}/hdir-gui.exe"),
        "/x/winget/packages/HunchulChoi.Hdir__DefaultSource/hdir.exe".into(),
        // (`portablePackageUserRoot` of the winget settings)
        "/my tools/hunchulchoi.hdir_s/hdir.exe".into(),
    ] {
        assert_eq!(at(&good), Some(Installed::Winget), "{good}");
    }
    for other in [
        "/x/WinGet/Packages/hunchulchoi.hdirx_y/hdir.exe",
        "/x/WinGet/Packages/other.hdir_y/hdir.exe",
        "/x/hunchulchoi.hdir_y/src/hdir.exe",
        "/x/WinGet/Links/hdir.exe",
    ] {
        assert_eq!(at(other), None, "{other}");
    }
}

/// The running exe cannot be replaced: also from a terminal it is only shown.
#[test]
fn winget_runs_after_hdir_has_ended() {
    let p = plan(Installed::Winget, v("0.1.3"), true, false);
    assert!(matches!(p, Plan::AfterQuit(_)), "{p:?}");
    assert_eq!(
        lines(p),
        ["winget upgrade --id hunchulchoi.hdir --exact --source winget"]
    );
}

/// winget has a version some days after its release: not told before.
#[test]
fn winget_is_asked_what_it_has() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering(WINGET_LIST);
    let exe = "/x/WinGet/Packages/hunchulchoi.hdir_s/hdir.exe";
    let r = check(&env(t.path(), Arc::clone(&fake), exe), 1000, false);
    assert_eq!(r.newer, Some((v("0.1.10"), Installed::Winget)));
    assert_eq!(fake.calls.lock().unwrap()[0].last().unwrap(), WINGET_URL);
}

#[test]
fn the_answer_of_winget_is_kept_in_its_own_file_for_ten_minutes() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering(WINGET_LIST);
    let exe = "/x/WinGet/Packages/hunchulchoi.hdir_s/hdir.exe";
    let e = env(t.path(), Arc::clone(&fake), exe);
    check(&e, 1000, false);
    let state = e.state.as_deref().unwrap();
    assert!(state.with_file_name("update-check-winget").is_file());
    let r = check(&e, 1000 + FRESH_SECS - 1, false);
    assert_eq!(fake.curls(), 1);
    assert_eq!(r.newer, Some((v("0.1.10"), Installed::Winget)));
    check(&e, 1000 + FRESH_SECS, false);
    assert_eq!(fake.curls(), 2);
}

#[test]
fn hdir_gui_beside_a_cargo_install_is_kept() {
    let t = tempfile::tempdir().unwrap();
    let suffix = std::env::consts::EXE_SUFFIX;
    std::fs::write(t.path().join(format!("hdir-gui{suffix}")), "").unwrap();
    let exe = t.path().join(format!("hdir{suffix}"));
    assert_eq!(
        installed_by_path(&exe, Some(t.path())),
        Some(Installed::Cargo { gui: true })
    );
}

#[test]
fn the_package_database_must_name_hdir_as_the_owner() {
    let exe = Path::new("/usr/bin/hdir");
    let by = |dpkg: Option<&str>, rpm: Option<&str>| {
        let fake = Fake {
            dpkg: dpkg.map(str::to_string),
            rpm: rpm.map(str::to_string),
            ..Fake::default()
        };
        let how = installed_by_package(exe, &fake);
        assert_eq!(
            fake.calls.lock().unwrap()[0],
            ["dpkg-query", "-S", "/usr/bin/hdir"].map(OsString::from)
        );
        how
    };
    assert_eq!(by(Some("hdir: /usr/bin/hdir\n"), None), Installed::Deb);
    assert_eq!(
        by(Some("hdir:arm64: /usr/bin/hdir\n"), None),
        Installed::Deb
    );
    assert_eq!(by(Some("other: /usr/bin/hdir\n"), None), Installed::Other);
    assert_eq!(by(None, Some("hdir")), Installed::Rpm);
    assert_eq!(by(None, Some("coreutils")), Installed::Other);
    assert_eq!(by(None, None), Installed::Other);
}

fn lines(p: Plan) -> Vec<String> {
    match p {
        Plan::Recopy => panic!("no commands"),
        Plan::Run(c) | Plan::AfterQuit(c) => c.iter().map(|a| shown(a)).collect(),
        Plan::Page => Vec::new(),
        Plan::Download(copy) => panic!("no commands: {copy:?}"),
    }
}

#[test]
fn each_installation_has_its_own_commands() {
    let to = v("0.1.3");
    let cmds = |how, root| lines(plan(how, to, false, root));
    assert_eq!(
        cmds(Installed::Brew { gui: false }, false),
        ["brew update", "brew upgrade hunchulchoi/tap/hdir"]
    );
    assert_eq!(
        cmds(Installed::Deb, false),
        [
            "sudo apt-get update",
            "sudo apt-get install --only-upgrade hdir"
        ]
    );
    assert_eq!(
        cmds(Installed::Deb, true),
        ["apt-get update", "apt-get install --only-upgrade hdir"]
    );
    assert_eq!(
        cmds(Installed::Rpm, false),
        ["sudo dnf upgrade --refresh hdir"]
    );
    assert_eq!(cmds(Installed::Rpm, true), ["dnf upgrade --refresh hdir"]);
    assert_eq!(
        cmds(Installed::Cargo { gui: false }, false),
        ["cargo install --locked --git https://github.com/hunchulchoi/hdir --tag v0.1.3"]
    );
    assert!(cmds(Installed::Cargo { gui: true }, false)[0].ends_with("--features gui"));
    assert_eq!(plan(Installed::Other, to, false, false), Plan::Page);
    assert_eq!(plan(Installed::Dev, to, false, false), Plan::Page);
}

#[test]
fn windows_cargo_cannot_replace_the_running_exe() {
    let p = plan(Installed::Cargo { gui: false }, v("0.1.3"), true, false);
    assert!(matches!(p, Plan::AfterQuit(_)), "{p:?}");
}

#[test]
fn only_hdirs_own_version_line_is_read_back() {
    assert_eq!(printed_version(b"hdir 0.1.3\n"), Some(v("0.1.3")));
    assert_eq!(printed_version(b"hdir 0.1.3\r\n"), Some(v("0.1.3")));
    for bad in ["0.1.3", "other 0.1.3", "hdir 0.1.3 extra", "hdir x", ""] {
        assert_eq!(printed_version(bad.as_bytes()), None, "{bad:?}");
    }
}

#[test]
fn homebrew_is_asked_through_its_bin_link() {
    // the Cellar folder of the old version may be gone after the upgrade
    for (exe, link) in [
        (
            "/opt/homebrew/Cellar/hdir/0.1.1/bin/hdir",
            "/opt/homebrew/bin/hdir",
        ),
        (
            "/home/linuxbrew/.linuxbrew/Cellar/hdir/0.1.1/bin/hdir",
            "/home/linuxbrew/.linuxbrew/bin/hdir",
        ),
    ] {
        let got = installed_program(Path::new(exe), Installed::Brew { gui: false });
        assert_eq!(got, Path::new(link), "{exe}");
    }
    let exe = Path::new("/usr/bin/hdir");
    assert_eq!(installed_program(exe, Installed::Deb), exe);
}

/// HDIR-304: `hdir.app` is in the formula's own prefix, and the user's link
/// goes to it through `opt`.
#[cfg(unix)]
#[test]
fn the_apps_program_is_still_homebrews_through_links() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(t.path()).unwrap().join("내 brew's");
    let keg = root.join("Cellar/hdir-gui/0.1.12");
    let inside = "hdir.app/Contents/MacOS/hdir-gui";
    let program = keg.join(inside);
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, "").unwrap();
    std::fs::create_dir_all(root.join("opt")).unwrap();
    symlink("../Cellar/hdir-gui/0.1.12", root.join("opt/hdir-gui")).unwrap();
    std::fs::create_dir_all(root.join("Applications")).unwrap();
    let app = root.join("Applications/hdir.app");
    symlink(root.join("opt/hdir-gui/hdir.app"), &app).unwrap();

    let brew = Installed::Brew { gui: true };
    for run_as in [
        root.join("opt/hdir-gui").join(inside),
        app.join("Contents/MacOS/hdir-gui"),
    ] {
        let exe = resolved(&run_as);
        assert_eq!(exe, program);
        assert_eq!(installed_by_path(&exe, None), Some(brew));
        assert_eq!(installed_program(&exe, brew), root.join("bin/hdir-gui"));
    }
    // a copy is not Homebrew's any more: an upgrade would not reach it
    let copy = Path::new("/Applications").join(inside);
    assert_eq!(installed_by_path(&copy, None), Some(Installed::AppCopy));
}

#[test]
fn a_copied_app_is_told_to_be_copied_again() {
    let at = |p: &str| installed_by_path(Path::new(p), None);
    let inside = "hdir.app/Contents/MacOS/hdir-gui";
    for copy in ["/Applications", "/Users/홍 길동/Applications", "/x/dist"] {
        assert_eq!(at(&format!("{copy}/{inside}")), Some(Installed::AppCopy));
    }
    // a build in a `target` folder stays one
    assert_eq!(
        at(&format!("/r/target/release/{inside}")),
        Some(Installed::Dev)
    );
    let got = plan(Installed::AppCopy, v("0.1.3"), false, false);
    assert_eq!(got, Plan::Recopy);
    for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
        let text = crate::i18n::with_lang(lang, recopy_lines).join("\n");
        assert!(
            text.contains("brew upgrade hunchulchoi/tap/hdir-gui"),
            "{text}"
        );
        assert!(
            text.contains("$(brew --prefix hdir-gui)/hdir.app"),
            "{text}"
        );
        assert!(text.contains("scripts/build-app.sh"), "{text}");
        assert!(!text.contains(RELEASES_URL), "{text}");
    }
}

#[test]
fn a_newer_version_is_reported_and_kept() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3\n");
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    let r = check(&e, 1000, false);
    assert_eq!(r.newer, Some((v("0.1.3"), Installed::Other)));
    assert!(r.ok && !r.skipped && r.checked == 1000);
    let kept = std::fs::read_to_string(kept_path(e.state.as_ref().unwrap(), Source::Site)).unwrap();
    assert_eq!(kept, "1000 site 0.1.3\n");
}

#[test]
fn an_older_or_equal_version_is_no_update_and_asks_no_database() {
    for body in ["0.1.1", "0.1.0", "0.0.9"] {
        let t = tempfile::tempdir().unwrap();
        let fake = Fake::answering(body);
        let r = check(&env(t.path(), fake.clone(), "/usr/bin/hdir"), 1000, false);
        assert_eq!(r.newer, None, "{body}");
        assert!(r.ok);
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }
}

#[test]
fn a_start_within_ten_minutes_uses_the_kept_answer() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3");
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    check(&e, 1000, false);
    let r = check(&e, 1000 + FRESH_SECS - 1, false);
    assert_eq!(fake.curls(), 1);
    assert_eq!((r.checked, r.newer.map(|n| n.0)), (1000, Some(v("0.1.3"))));
    check(&e, 1000 + FRESH_SECS, false);
    assert_eq!(fake.curls(), 2);
    // asked for by the person: always a request
    check(&e, 1000 + FRESH_SECS + 1, true);
    assert_eq!(fake.curls(), 3);
}

#[test]
fn a_clock_that_went_back_does_not_block_checks() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3");
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    check(&e, 2_000_000, false);
    let r = check(&e, 1000, false);
    assert_eq!((fake.curls(), r.checked), (2, 1000));
}

#[test]
fn a_failed_check_keeps_the_old_answer_and_is_not_taken_for_one() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3");
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    check(&e, 1000, false);
    *fake.body.lock().unwrap() = None;
    let r = check(&e, 5000, false);
    assert!(!r.ok);
    assert_eq!(r.newer.map(|n| n.0), Some(v("0.1.3")));
    // back online and started again: asked, not told the old answer
    *fake.body.lock().unwrap() = Some("0.1.4".into());
    let r = check(&e, 5001, false);
    assert!(r.ok);
    assert_eq!(r.newer.map(|n| n.0), Some(v("0.1.4")));
    assert_eq!(fake.curls(), 3);
}

#[test]
fn an_odd_answer_is_a_failed_check_and_none_of_it_is_kept() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("<html>\x1b]0;evil\x07 0.9.9</html>");
    let e = env(t.path(), fake, "/usr/local/bin/hdir");
    let r = check(&e, 1000, false);
    assert!(!r.ok && r.newer.is_none());
    assert!(!e.state.as_ref().unwrap().parent().unwrap().exists());
}

#[test]
fn homebrew_reads_the_formula_and_keeps_it_apart() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("url \"https://x/refs/tags/v0.1.2.tar.gz\"");
    let brew = env(
        t.path(),
        fake.clone(),
        "/opt/homebrew/Cellar/hdir/0.1.1/bin/hdir",
    );
    let r = check(&brew, 1000, false);
    assert_eq!(r.newer, Some((v("0.1.2"), Installed::Brew { gui: false })));
    assert_eq!(fake.calls.lock().unwrap()[0].last().unwrap(), FORMULA_URL);
    // another installation's start does not take the formula's answer
    let other = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    check(&other, 1001, false);
    assert_eq!(fake.curls(), 2);
}

#[test]
fn a_build_in_target_is_only_checked_when_asked() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3");
    let e = env(t.path(), fake.clone(), "/x/target/release/hdir");
    let r = check(&e, 1000, false);
    assert!(r.skipped && r.newer.is_none());
    assert_eq!(fake.curls(), 0);
    assert!(!e.state.as_ref().unwrap().parent().unwrap().exists());
    let r = check(&e, 1000, true);
    assert_eq!(r.newer, Some((v("0.1.3"), Installed::Dev)));
}

#[test]
fn this_test_program_counts_as_a_build() {
    // the real `Env` of any `cargo test` or `cargo run` checks nothing by
    // itself; only the paths are read here
    let real = Env::real();
    let exe = resolved(real.exe.as_deref().unwrap());
    if std::env::var_os("CARGO_TARGET_DIR").is_none() {
        assert_eq!(installed_by_path(&exe, None), Some(Installed::Dev));
    }
}

#[test]
fn the_environment_variable_turns_the_check_off() {
    let off = |v: Option<&str>| env_off(v.map(std::ffi::OsStr::new));
    assert!(off(Some("1")) && off(Some("yes")));
    assert!(!off(None) && !off(Some("")) && !off(Some("0")));
}

#[cfg(unix)]
#[test]
fn processes_give_stdout_of_a_success_only_and_bounded() {
    let p = Processes::default();
    let sh = |s: &str| ["/bin/sh", "-c", s].map(OsString::from);
    assert_eq!(p.output(&sh("printf abc"), 10), Some(b"abc".to_vec()));
    assert_eq!(p.output(&sh("printf abc; exit 3"), 10), None);
    assert_eq!(p.output(&sh("yes"), 100), None);
    assert_eq!(p.output(&[OsString::from("/no/such curl")], 10), None);
    // and why
    let why = |s: &str| p.run(&sh(s), 10).unwrap_err();
    assert_eq!(why("printf abc; exit 3"), Ended::Code(Some(3)));
    assert_eq!(why("kill -9 $$"), Ended::Code(None));
    assert_eq!(why("printf 12345678901"), Ended::TooLong);
    let none = p.run(&[OsString::from("/no/such curl")], 10);
    assert_eq!(none, Err(Ended::NotStarted));
}

#[cfg(unix)]
#[test]
fn a_program_that_does_not_end_is_killed_at_the_deadline() {
    let p = Processes {
        deadline: Duration::from_millis(200),
        ..Processes::default()
    };
    let start = Instant::now();
    let argv = ["/bin/sh", "-c", "exec sleep 30"].map(OsString::from);
    assert_eq!(p.run(&argv, 10), Err(Ended::Late));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[test]
fn stop_kills_the_running_program_and_starts_no_other() {
    let p = Arc::new(Processes::default());
    let q = p.clone();
    let argv = ["/bin/sh", "-c", "exec sleep 30"].map(OsString::from);
    let worker = std::thread::spawn(move || q.run(&argv, 10));
    while p.lock().live.is_empty() {
        std::thread::sleep(Duration::from_millis(2));
    }
    let start = Instant::now();
    p.stop();
    assert_eq!(worker.join().unwrap(), Err(Ended::Stopped));
    assert!(start.elapsed() < Duration::from_secs(5));
    let echo = ["/bin/sh", "-c", "echo x"].map(OsString::from);
    assert_eq!(p.run(&echo, 10), Err(Ended::Stopped));
}

#[cfg(unix)]
#[test]
fn a_stream_gives_what_comes_until_it_is_told_to_end() {
    let p = Processes::default();
    let sh = |s: &str| ["/bin/sh", "-c", s].map(OsString::from);
    let long = Duration::from_secs(60);
    let read = |s: &str| {
        let mut got = Vec::new();
        let ended = p.stream(&sh(s), long, &mut |piece| {
            got.extend_from_slice(piece);
            true
        });
        (ended, got)
    };
    assert_eq!(read("printf abc"), (Ok(()), b"abc".to_vec()));
    let more = read("head -c 300000 /dev/zero");
    assert_eq!((more.0, more.1.len()), (Ok(()), 300_000));
    let failed = read("printf ab; exit 22");
    assert_eq!(failed, (Err(Ended::Code(Some(22))), b"ab".to_vec()));
    let none = p.stream(&[OsString::from("/no/such curl")], long, &mut |_| true);
    assert_eq!(none, Err(Ended::NotStarted));
    // one that says nothing is asked about all the same, and is killed
    let mut asked = 0;
    let ended = p.stream(&sh("exec sleep 300"), long, &mut |piece| {
        assert!(piece.is_empty());
        asked += 1;
        asked < 3
    });
    assert_eq!((ended, asked), (Err(Ended::Stopped), 3));
    let late = p.stream(&sh("exec sleep 300"), Duration::ZERO, &mut |_| true);
    assert_eq!(late, Err(Ended::Late));
    assert!(p.lock().live.is_empty());
}

/// The same where it is used.
#[cfg(windows)]
#[test]
fn a_stream_on_windows_is_read_and_ended() {
    let p = Processes::default();
    let long = Duration::from_secs(120);
    let cmd = |s: &str| ["cmd.exe", "/d", "/c", s].map(OsString::from);
    let mut got = Vec::new();
    let ended = p.stream(&cmd("echo abc& exit 22"), long, &mut |piece| {
        got.extend_from_slice(piece);
        true
    });
    assert_eq!(ended, Err(Ended::Code(Some(22))));
    assert_eq!(got, b"abc\r\n");
    // it writes for five minutes, unless it is told to end
    let ping = ["ping.exe", "-n", "300", "127.0.0.1"].map(OsString::from);
    let start = Instant::now();
    let ended = p.stream(&ping, long, &mut |piece| piece.is_empty());
    assert_eq!(ended, Err(Ended::Stopped));
    assert!(start.elapsed() < long && p.lock().live.is_empty());
}

#[cfg(unix)]
#[test]
fn stop_ends_a_stream() {
    let p = Processes::default();
    let argv = ["/bin/sh", "-c", "exec sleep 300"].map(OsString::from);
    let ended = std::thread::scope(|s| {
        let worker = s.spawn(|| p.stream(&argv, Duration::from_secs(120), &mut |_| true));
        while p.lock().live.is_empty() {
            std::thread::sleep(Duration::from_millis(2));
        }
        p.stop();
        worker.join().unwrap()
    });
    assert_eq!(ended, Err(Ended::Stopped));
}

/// Only an hdir of a zip, and only where there is such a zip.
#[test]
fn the_downloads_folder_is_for_an_unknown_installation_alone() {
    let t = tempfile::tempdir().unwrap();
    let folder = t.path().join("Downloads 한글");
    let newer = |exe: &str, found: Option<PathBuf>| {
        let mut e = env(t.path(), Fake::answering("0.1.2"), exe);
        (e.linux, e.state) = (false, None);
        e.downloads = Some(Arc::new(move || found.clone()));
        let report = check(&e, 1000, true);
        let (version, how) = report.newer.unwrap();
        let plan = e.plan(how, version, report.downloads.as_deref());
        (report.downloads, plan)
    };
    let (found, plan) = newer("/opt/hdir/hdir.exe", Some(folder.clone()));
    assert_eq!(found, Some(folder.clone()));
    let Plan::Download(copy) = plan else {
        panic!("{plan:?}");
    };
    assert_eq!((copy.version, &copy.downloads), (v("0.1.2"), &folder));
    assert_eq!(newer("/opt/hdir/hdir.exe", None), (None, Plan::Page));
    // a build of one's own keeps the page
    let dev = newer("/src/target/release/hdir.exe", Some(folder.clone()));
    assert_eq!(dev, (None, Plan::Page));
    let cargo = newer("/home/me/.cargo/bin/hdir", Some(folder));
    assert!(matches!(cargo, (None, Plan::Run(_))), "{cargo:?}");
}

const GUI_CELLAR: &str = "/opt/homebrew/Cellar/hdir-gui/0.1.1/bin/hdir-gui";
const TUI_CELLAR: &str = "/opt/homebrew/Cellar/hdir/0.1.1/bin/hdir";

#[test]
fn each_homebrew_formula_reads_and_upgrades_only_itself() {
    // both installed: one prefix, one kept-answer file
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("url \"https://x/refs/tags/v0.1.2.tar.gz\"");
    for (now, exe, url, upgrade, link) in [
        (
            1000,
            TUI_CELLAR,
            FORMULA_URL,
            "brew upgrade hunchulchoi/tap/hdir",
            "/opt/homebrew/bin/hdir",
        ),
        (
            1001,
            GUI_CELLAR,
            "https://raw.githubusercontent.com/hunchulchoi/homebrew-tap/HEAD/Formula/hdir-gui.rb",
            "brew upgrade hunchulchoi/tap/hdir-gui",
            "/opt/homebrew/bin/hdir-gui",
        ),
    ] {
        let before = fake.curls();
        let r = check(&env(t.path(), fake.clone(), exe), now, false);
        assert_eq!(fake.curls(), before + 1, "{exe}: the other one's answer");
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.last().unwrap().last().unwrap(), url, "{exe}");
        drop(calls);
        let (version, how) = r.newer.expect(exe);
        assert_eq!(
            lines(plan(how, version, false, false)),
            ["brew update", upgrade]
        );
        assert_eq!(r.program.as_deref(), Some(Path::new(link)), "{exe}");
    }
}

#[test]
fn the_formula_is_a_whole_path_part() {
    let at = |p: &str| installed_by_path(Path::new(p), None);
    for prefix in ["/opt/homebrew", "/home/linuxbrew/.linuxbrew", "/x/한글 'q'"] {
        for (formula, gui) in [("hdir", false), ("hdir-gui", true)] {
            let exe = format!("{prefix}/Cellar/{formula}/0.1.1/bin/{formula}");
            assert_eq!(at(&exe), Some(Installed::Brew { gui }), "{exe}");
        }
    }
    for other in ["hdir-git", "hdir-gui-beta", "xhdir"] {
        let exe = format!("/opt/homebrew/Cellar/{other}/0.1.1/bin/hdir");
        assert_eq!(at(&exe), None, "{exe}");
    }
}

#[test]
fn a_cargo_installed_hdir_gui_is_told_apart() {
    let t = tempfile::tempdir().unwrap();
    let exe = t
        .path()
        .join(format!("hdir-gui{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&exe, "").unwrap();
    let how = installed_by_path(&exe, Some(t.path())).unwrap();
    assert_eq!(how, Installed::CargoGui);
}

#[test]
fn the_version_line_is_read_back() {
    let line = format!("{}\n", crate::cli::version_line());
    assert_eq!(line, format!("hdir {}\n", crate::VERSION));
    assert_eq!(printed_version(line.as_bytes()), Some(v(crate::VERSION)));
}

#[test]
fn the_version_flag_ends_the_start_of_hdir_gui() {
    use crate::startup::{Prepared, Program, UserDirs, prepare_with};
    for flag in ["--version", "-V"] {
        let got = prepare_with(
            [OsString::from(flag)],
            false,
            Some(Program::Gui),
            UserDirs::default(),
        );
        assert!(matches!(got, Prepared::Exit(0, _)), "{flag}");
    }
}

#[test]
fn a_cargo_installed_program_updates_only_itself_from_hdir_gui() {
    // `hdir` beside it or not: it must not appear or be replaced
    for beside in [false, true] {
        let t = tempfile::Builder::new()
            .prefix("cargo 한글 'q' ")
            .tempdir()
            .unwrap();
        let suffix = std::env::consts::EXE_SUFFIX;
        let exe = t.path().join(format!("hdir-gui{suffix}"));
        std::fs::write(&exe, "").unwrap();
        if beside {
            std::fs::write(t.path().join(format!("hdir{suffix}")), "").unwrap();
        }
        let how = installed_by_path(&exe, Some(t.path())).unwrap();
        for windows in [false, true] {
            assert_eq!(
                lines(plan(how, v("0.1.3"), windows, false)),
                [
                    "cargo install --locked --git https://github.com/hunchulchoi/hdir --tag v0.1.3 \
                     --features gui --bin hdir-gui"
                ],
                "beside: {beside}"
            );
        }
    }
}

#[test]
fn the_kept_answers_of_hdir_and_hdir_gui_both_survive() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("url \"https://x/refs/tags/v0.1.2.tar.gz\"");
    let tui = env(t.path(), fake.clone(), TUI_CELLAR);
    let gui = env(t.path(), fake.clone(), GUI_CELLAR);
    check(&tui, 1000, false);
    *fake.body.lock().unwrap() = Some(b"url \"https://x/refs/tags/v0.1.3.tar.gz\"".to_vec());
    check(&gui, 1001, false);
    assert_eq!(fake.curls(), 2);
    // both still fresh: neither asks again, each has its own
    for (e, checked, version) in [(&tui, 1000, "0.1.2"), (&gui, 1001, "0.1.3")] {
        let r = check(e, 1002, false);
        assert_eq!(
            (r.checked, r.newer.map(|n| n.0)),
            (checked, Some(v(version)))
        );
    }
    assert_eq!(fake.curls(), 2);
}

/// brew's `Cellar` may be a link to a folder of any name, or be in brew's own
/// repository: neither has the links of the prefix beside it.
#[cfg(unix)]
#[test]
fn homebrew_is_known_wherever_its_cellar_is() {
    use std::os::unix::fs::symlink;
    for (gui, name) in [(false, "hdir"), (true, "hdir-gui")] {
        for (real, receipt) in [("큰 디스크/brew's", true), ("repo/Cellar", false)] {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().canonicalize().unwrap();
            let keg = root.join(real).join(name).join("0.1.1");
            std::fs::create_dir_all(keg.join("bin")).unwrap();
            let exe = keg.join("bin").join(name);
            std::fs::write(&exe, "").unwrap();
            if receipt {
                std::fs::write(keg.join("INSTALL_RECEIPT.json"), "{}").unwrap();
            }
            let (prefix, other) = (root.join("prefix"), root.join("other"));
            for p in [&prefix, &other] {
                std::fs::create_dir_all(p.join("bin")).unwrap();
            }
            symlink(root.join(real), prefix.join("Cellar")).unwrap();
            let link = prefix.join("bin").join(name);
            symlink(&exe, &link).unwrap();
            // another installation, not this one
            std::fs::write(other.join("theirs"), "").unwrap();
            symlink(other.join("theirs"), other.join("bin").join(name)).unwrap();
            let fake = Fake::answering("url \"https://x/refs/tags/v0.1.3.tar.gz\"");
            let program = |started: &Path, prefixes: &[&PathBuf]| {
                let mut e = env(t.path(), fake.clone(), started.to_str().unwrap());
                e.brew_prefixes = prefixes.iter().map(|p| p.to_path_buf()).collect();
                let r = check(&e, 1000, false);
                assert_eq!(r.newer, Some((v("0.1.3"), Installed::Brew { gui })));
                r.program.unwrap()
            };
            assert_eq!(program(&exe, &[&other, &prefix]), link);
            // macOS says how it was started
            assert_eq!(program(&link, &[]), link);
            // ... which may be a link that stays with this version
            let own = root.join("own");
            symlink(&exe, &own).unwrap();
            assert_eq!(program(&own, &[&other, &prefix]), link);
        }
    }
}

/// A folder that only looks like a keg.
#[test]
fn a_folder_without_a_receipt_is_not_homebrew() {
    let t = tempfile::tempdir().unwrap();
    let keg = t.path().join("hdir").join("0.1.1");
    std::fs::create_dir_all(keg.join("bin")).unwrap();
    let exe = keg.join("bin").join("hdir");
    assert_eq!(installed_by_path(&exe, None), None);
    std::fs::write(keg.join("INSTALL_RECEIPT.json"), "{}").unwrap();
    assert_eq!(
        installed_by_path(&exe, None),
        Some(Installed::Brew { gui: false })
    );
    let other = t.path().join("tool").join("1").join("bin");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(t.path().join("tool/1/INSTALL_RECEIPT.json"), "{}").unwrap();
    assert_eq!(installed_by_path(&other.join("hdir"), None), None);
}

/// hdir 0.1.9 kept every answer in one file.
#[test]
fn the_kept_answer_of_an_older_hdir_is_removed() {
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.3");
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    let old = e.state.clone().unwrap();
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, "1000 site 0.1.2\n").unwrap();
    let r = check(&e, 1001, false);
    assert_eq!((fake.curls(), r.newer.map(|n| n.0)), (1, Some(v("0.1.3"))));
    let left: Vec<_> = std::fs::read_dir(old.parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    assert_eq!(left, ["update-check-site"]);
}

#[test]
fn quiet_is_for_one_version_and_ends_unless_it_was_for_ever() {
    let v = |s: &str| Version::parse(s).unwrap();
    let day = Quiet {
        version: v("0.1.3"),
        until: 1_000 + LATER_SECS,
    };
    for (version, now, holds) in [
        ("0.1.3", 1_000, true),
        ("0.1.3", 999 + LATER_SECS, true),
        ("0.1.3", 1_000 + LATER_SECS, false),
        ("0.1.4", 1_000, false),
        // the clock went back: not quiet for longer than a day
        ("0.1.3", 0, false),
    ] {
        assert_eq!(day.holds(v(version), now), holds, "{version} {now}");
    }
    let never = Quiet {
        until: u64::MAX,
        ..day
    };
    assert!(never.holds(v("0.1.3"), 0) && never.holds(v("0.1.3"), u64::MAX - 1));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("새 폴더").join("update-quiet-site");
    assert_eq!(read_quiet(&file), None);
    for q in [day, never] {
        write_quiet(&file, q).unwrap();
        assert_eq!(read_quiet(&file), Some(q));
    }
    // "never" stays, and so does what is known of a newer one
    keep_quiet(&file, day);
    assert_eq!(read_quiet(&file), Some(never));
    assert_eq!(claim(&file, v("0.1.3"), 5_000), Some(u64::MAX));
    assert_eq!(claim(&file, v("0.1.2"), 5_000), Some(5_000 + LATER_SECS));
    assert_eq!(read_quiet(&file), Some(never));
    // the first one tells of a newer one, the second does not
    assert_eq!(claim(&file, v("0.1.4"), 5_000), None);
    assert_eq!(claim(&file, v("0.1.4"), 5_001), Some(5_000 + CLAIM_SECS));
    // it never did: another one may
    assert_eq!(claim(&file, v("0.1.4"), 5_000 + CLAIM_SECS), None);
    // a folder that cannot be made: everyone tells it
    let blocked = file.join("under a file").join("update-quiet-site");
    assert_eq!(claim(&blocked, v("0.1.4"), 5_000), None);
    assert_eq!(claim(&blocked, v("0.1.4"), 5_000), None);
    for bad in ["", "x 0.1.3", "5", "5 0.1", "-1 0.1.3"] {
        std::fs::write(&file, bad).unwrap();
        assert_eq!(read_quiet(&file), None, "{bad}");
    }
}

/// Windows replaces no file that somebody reads: another hdir that looks at
/// it just then takes the answer away from nobody.
#[test]
fn an_answer_is_kept_while_another_one_reads_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("update-quiet");
    let version = Version::parse("0.1.3").unwrap();
    let day = Quiet {
        version,
        until: 86_400,
    };
    keep_quiet(&file, day);
    let reader = std::fs::File::open(&file).unwrap();
    let never = Quiet {
        version,
        until: u64::MAX,
    };
    let writer = {
        let file = file.clone();
        std::thread::spawn(move || keep_quiet(&file, never))
    };
    std::thread::sleep(std::time::Duration::from_millis(60));
    drop(reader);
    writer.join().unwrap();
    let kept = std::fs::read_to_string(&file).unwrap();
    assert_eq!(kept, format!("{} 0.1.3\n", u64::MAX));
}

#[cfg(unix)]
#[test]
fn a_program_that_is_just_starting_does_not_keep_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let start = alone(&dir.path().join("f"), crate::testutil::HeldStart::new);
    let file = std::fs::File::open(dir.path().join("f.lock")).unwrap();
    let again = file.try_lock();
    drop(start);
    assert!(again.is_ok(), "{again:?}");
}

#[test]
fn what_is_new_is_asked_only_about_a_newer_version() {
    const TEXT: &str = "## 0.1.3\nko: 셋\nen: three\n";
    let t = tempfile::tempdir().unwrap();
    let fake = Fake::answering("0.1.1");
    *fake.changes.lock().unwrap() = Some(TEXT.into());
    let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
    let r = check(&e, 1000, false);
    assert!(r.newer.is_none() && r.changes.is_empty());
    assert_eq!(fake.asked_changes.load(SeqCst), 0, "nothing to tell");
    *fake.body.lock().unwrap() = Some(b"0.1.3".to_vec());
    let r = check(&e, 1000 + FRESH_SECS, false);
    assert_eq!(r.changes, crate::changes::parse(TEXT));
    assert_eq!(r.changes.len(), 1);
    assert_eq!(fake.asked_changes.load(SeqCst), 1);
    // the kept answer has only the version
    let r = check(&e, 1001 + FRESH_SECS, false);
    assert_eq!((fake.curls(), r.changes.len()), (2, 1));
}

/// The version is what counts: it is told without them.
#[test]
fn a_version_is_told_when_its_changes_cannot_be_read() {
    for answer in [None, Some("<html>404</html>")] {
        let t = tempfile::tempdir().unwrap();
        let fake = Fake::answering("0.1.3");
        *fake.changes.lock().unwrap() = answer.map(String::from);
        let e = env(t.path(), fake.clone(), "/usr/local/bin/hdir");
        for now in [1000, 1000 + 2 * FRESH_SECS] {
            let r = check(&e, now, false);
            assert!(r.ok && r.newer.is_some() && r.changes.is_empty());
            assert!(!r.offer_offline, "the internet was reached");
        }
        assert_eq!(fake.asked_changes.load(SeqCst), 2);
    }
}

/// As the request for the version: https only, bounded, nothing sent.
#[test]
fn the_request_for_the_changes_is_the_one_for_the_version() {
    let with = |url: &str, size: &str| {
        let argv = curl_argv(Source::Site);
        let old = [SITE_URL.to_string(), LIMIT.to_string()];
        let new = [url, size].map(OsString::from);
        (argv.into_iter())
            .map(|a| match old.iter().position(|o| a == **o) {
                Some(i) => new[i].clone(),
                None => a,
            })
            .collect::<Vec<_>>()
    };
    let limit = LIMIT.to_string();
    assert_eq!(changes_argv(), with(crate::changes::URL, &limit));
}
