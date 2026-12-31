//! Whether the system has updates waiting (HDIR-560), for the overview of the
//! system monitor. Linux is answered from the index already on the machine
//! (apt or dnf, nothing fetched), here or on a server, through the packages
//! window's [`Runner`]. macOS and Windows have to ask Apple or Microsoft:
//! the pane does that only when a key is pressed. Everything here only reads.
//! All of it blocks: a worker's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::i18n::t;
use crate::packages::{
    Kind, Package, apt_index_args, apt_upgradable_args, dnf_update_records, parse_age_days,
    parse_apt_index, words,
};
use crate::packages_audit::{apt_secure_line, dnf_advisories};
use crate::packages_run::Runner;
use crate::services::MISSING_CODE;
use crate::session::CmdOutput;

/// The system whose way of asking is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub count: usize,
    /// How many of them are security updates; `None`: not told.
    pub security: Option<usize>,
    /// Linux: the answer comes from the index on the machine, this many days
    /// old (`Some(None)`: age not told).
    pub index: Option<Option<u64>>,
}

/// A command that only reads what is on the machine.
const LOCAL_LIMIT: Duration = Duration::from_secs(120);
/// One that asks a vendor's server.
const ASK_LIMIT: Duration = Duration::from_secs(300);

/// Ends as `windows` scripts do where PowerShell is restricted.
const LIMITED: i32 = crate::monitor_windows::LIMITED;

fn run(
    r: &dyn Runner,
    argv: &[String],
    limit: Duration,
    cancel: &AtomicBool,
) -> Result<CmdOutput, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(crate::session::cancelled_msg().into());
    }
    Ok(r.run(argv, limit, cancel))
}

fn said(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

/// Why a command gave no answer: what it says on stderr that is no warning
/// (apt warns about its command line first), else on stdout, else its exit
/// code.
fn why(out: &CmdOutput) -> String {
    let errors: Vec<String> = said(&out.stderr)
        .lines()
        .filter(|l| !l.trim_start().starts_with("WARNING:"))
        .map(str::to_string)
        .collect();
    let errors = errors.join("\n");
    let text = if errors.trim().is_empty() {
        &out.stdout
    } else {
        errors.as_bytes()
    };
    let code = out.code.map_or_else(|| "?".into(), |c| c.to_string());
    let line =
        crate::session::first_line(text, &crate::tr!("종료 코드 {code}", "exit code {code}"));
    crate::compare_view::sanitize(&line)
}

fn missing(out: &CmdOutput) -> bool {
    out.code == Some(MISSING_CODE)
}

/// apt or dnf of the machine `r` reaches, from the index it already has.
pub fn check_linux(r: &dyn Runner, cancel: &AtomicBool) -> Result<Found, String> {
    let os = run(r, &words(&["uname", "-s"]), LOCAL_LIMIT, cancel)?;
    if os.code != Some(0) {
        return Err(why(&os));
    }
    let os = crate::compare_view::sanitize(said(&os.stdout).trim());
    if os != "Linux" {
        return Err(crate::tr!("Linux가 아님 ({os})", "not Linux ({os})"));
    }
    let apt = run(r, &apt_upgradable_args(), LOCAL_LIMIT, cancel)?;
    if !missing(&apt) {
        return check_apt(r, &apt, cancel);
    }
    let dnf = run(r, &dnf_cached_args(&["check-update"]), LOCAL_LIMIT, cancel)?;
    if !missing(&dnf) {
        return check_dnf(r, &dnf, cancel);
    }
    Err(t("apt도 dnf도 없음", "neither apt nor dnf is there").into())
}

fn check_apt(r: &dyn Runner, out: &CmdOutput, cancel: &AtomicBool) -> Result<Found, String> {
    let text = said(&out.stdout);
    // apt always heads its list: silence is no answer
    if out.code != Some(0) || !text.lines().any(|l| l.starts_with("Listing")) {
        return Err(why(out));
    }
    let index = run(r, &apt_index_args(""), LOCAL_LIMIT, cancel)?;
    let index = (index.code == Some(0))
        .then(|| parse_apt_index(&index.stdout))
        .flatten();
    if index.as_ref().is_some_and(|i| i.missing) {
        return Err(t(
            "패키지 색인이 없음 (apt update 필요)",
            "there is no package index (run apt update)",
        )
        .into());
    }
    let newer = || text.lines().filter(|l| l.contains("[upgradable from:"));
    Ok(Found {
        count: newer().count(),
        security: Some(newer().filter(|l| apt_secure_line(l)).count()),
        index: Some(index.and_then(|i| i.age_days)),
    })
}

/// `dnf`, from its cache alone.
fn dnf_cached_args(what: &[&str]) -> Vec<String> {
    let mut args = words(&["dnf", "-q", "--cacheonly"]);
    args.extend(words(what));
    args
}

/// When dnf's newest repository index was written, and the time now.
const DNF_AGE_SCRIPT: &str = "stat -c %Y /var/cache/dnf/*/repodata/repomd.xml \
/var/cache/libdnf5/*/repodata/repomd.xml 2>/dev/null | sort -rn | head -n 1 | grep . || echo; \
date +%s";

fn check_dnf(r: &dyn Runner, out: &CmdOutput, cancel: &AtomicBool) -> Result<Found, String> {
    // 100: there are updates
    if !matches!(out.code, Some(0 | 100)) {
        return Err(why(out));
    }
    let records = dnf_update_records(&out.stdout);
    let updates: Vec<Package> = records
        .iter()
        .filter(|w| w.len() == 3 && w[0].contains('.'))
        .map(|w| Package {
            name: w[0].clone(),
            id: w[0].clone(),
            kind: Kind::System,
            installed: String::new(),
            available: None,
            description: String::new(),
            pinned: false,
            usable: true,
            versions_of_id: 1,
            requested: true,
        })
        .collect();
    if out.code == Some(100) && updates.is_empty() {
        return Err(t(
            "dnf의 답을 알아보지 못함",
            "dnf's answer was not understood",
        )
        .into());
    }
    let list = dnf_cached_args(&["updateinfo", "list", "--security"]);
    let list = run(r, &list, LOCAL_LIMIT, cancel)?;
    let security = (list.code == Some(0)).then(|| dnf_advisories(&updates, &list.stdout).0.len());
    let age = run(
        r,
        &words(&["sh", "-c", DNF_AGE_SCRIPT]),
        LOCAL_LIMIT,
        cancel,
    )?;
    Ok(Found {
        count: updates.len(),
        security,
        index: Some(parse_age_days(&age.stdout)),
    })
}

/// The entries of `softwareupdate -l`, and how many of them are security
/// ones; `None`: it is no answer.
pub fn parse_softwareupdate(out: &str) -> Option<(usize, usize)> {
    let mut entries: Vec<String> = Vec::new();
    for line in out.lines() {
        if let Some(entry) = line.trim_start().strip_prefix("* ") {
            entries.push(entry.to_string());
        } else if line.starts_with([' ', '\t'])
            && let Some(last) = entries.last_mut()
        {
            // the title, below the label
            last.push_str(line);
        }
    }
    if entries.is_empty() {
        return out.contains("No new software available").then_some((0, 0));
    }
    let security = |e: &&String| {
        ["Security", "Background Security Improvement"]
            .iter()
            .any(|w| e.contains(w))
    };
    Some((entries.len(), entries.iter().filter(security).count()))
}

/// Ask Apple (`softwareupdate -l`).
pub fn check_mac(r: &dyn Runner, cancel: &AtomicBool) -> Result<Found, String> {
    let out = run(r, &words(&["softwareupdate", "-l"]), ASK_LIMIT, cancel)?;
    // "No new software available." is said on stderr
    let text = format!("{}\n{}", said(&out.stdout), said(&out.stderr));
    match parse_softwareupdate(&text) {
        Some((count, security)) if out.code == Some(0) => Ok(Found {
            count,
            security: Some(security),
            index: None,
        }),
        _ => Err(why(&out)),
    }
}

/// A search only: nothing is downloaded or installed.
pub const WINDOWS_SCRIPT: &str = include_str!("os_updates_windows.ps1");

pub fn windows_argv() -> Vec<String> {
    let line = crate::monitor_windows::encoded(WINDOWS_SCRIPT);
    line.split(' ').map(str::to_string).collect()
}

/// What [`WINDOWS_SCRIPT`] printed: the updates, the security ones among them.
pub fn parse_windows(out: &str) -> Result<(usize, usize), String> {
    let unread = || t("답을 읽지 못함", "the answer could not be read").to_string();
    for line in out.lines() {
        let fields: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        match fields[..] {
            ["@@hdir:updates", count, security] => {
                let n = |s: &str| s.parse().map_err(|_| unread());
                return Ok((n(count)?, n(security)?));
            }
            ["@@hdir:error", code, ref said @ ..] => {
                let said = crate::compare_view::sanitize(&said.join(" "));
                // ERROR_SERVICE_DISABLED
                return Err(if code.eq_ignore_ascii_case("80070422") {
                    crate::tr!(
                        "Windows Update 서비스가 꺼져 있음 (0x{code})",
                        "the Windows Update service is off (0x{code})"
                    )
                } else {
                    format!("{said} (0x{code})")
                });
            }
            _ => {}
        }
    }
    Err(unread())
}

/// Ask Windows Update.
pub fn check_windows(r: &dyn Runner, cancel: &AtomicBool) -> Result<Found, String> {
    let out = run(r, &windows_argv(), ASK_LIMIT, cancel)?;
    if out.code == Some(LIMITED) {
        return Err(t(
            "이 컴퓨터의 보안 정책이 PowerShell을 제한해서 확인할 수 없음 (제한된 언어 모드)",
            "this computer's policy limits PowerShell (constrained language mode)",
        )
        .into());
    }
    let text = said(&out.stdout);
    if !text.contains("@@hdir:") {
        return Err(why(&out));
    }
    let (count, security) = parse_windows(&text)?;
    Ok(Found {
        count,
        security: Some(security),
        index: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CmdOutput;
    use std::sync::Mutex;

    /// Answers by the command line; anything else is a missing program.
    struct Fake {
        answers: Vec<(&'static str, i32, &'static str, &'static str)>,
        asked: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(answers: Vec<(&'static str, i32, &'static str, &'static str)>) -> Self {
            Fake {
                answers,
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String], _l: Duration, _c: &AtomicBool) -> CmdOutput {
            let line = argv.join(" ");
            self.asked.lock().unwrap().push(line.clone());
            let found = self.answers.iter().find(|a| line.starts_with(a.0));
            let (code, out, err) =
                found.map_or((MISSING_CODE, "", "not found"), |a| (a.1, a.2, a.3));
            CmdOutput {
                code: Some(code),
                stdout: out.into(),
                stderr: err.into(),
            }
        }
    }

    fn go(
        f: fn(&dyn Runner, &AtomicBool) -> Result<Found, String>,
        r: &Fake,
    ) -> Result<Found, String> {
        f(r, &AtomicBool::new(false))
    }

    const APT: &str = "Listing...\n\
base-files/noble-updates 13ubuntu10.1 amd64 [upgradable from: 13ubuntu10]\n\
libssl3t64/noble-updates,noble-security 3.0.13-0ubuntu3.4 amd64 [upgradable from: 3.0.13-0ubuntu3]\n\
openssl/noble-security 3.0.13-0ubuntu3.4 amd64 [upgradable from: 3.0.13-0ubuntu3]\n";

    /// `apt_index_args`: the index time, now, the index files.
    const INDEX: &str = "1000000\n1172800\n/var/lib/apt/lists/x_Packages\n";

    #[test]
    fn apt_s_updates_are_counted_with_the_security_ones_and_the_index_age() {
        let r = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            (
                "apt list",
                0,
                APT,
                "WARNING: apt does not have a stable CLI interface.\n",
            ),
            ("sh -c", 0, INDEX, ""),
        ]);
        let want = Found {
            count: 3,
            security: Some(2),
            index: Some(Some(2)),
        };
        assert_eq!(go(check_linux, &r), Ok(want));
        assert!(
            r.asked
                .lock()
                .unwrap()
                .iter()
                .all(|c| !c.contains("update ") && !c.starts_with("apt-get")),
            "nothing is fetched"
        );
    }

    #[test]
    fn an_apt_with_no_answer_or_no_index_is_unknown_not_none() {
        let no_listing = Fake::new(vec![("uname", 0, "Linux\n", ""), ("apt list", 0, "", "")]);
        assert!(go(check_linux, &no_listing).is_err());
        let failed = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            (
                "apt list",
                100,
                "",
                "WARNING: apt does not have a stable CLI interface. Use with caution in scripts.\n\n\
E: broken sources\n",
            ),
        ]);
        let why = go(check_linux, &failed).unwrap_err();
        assert!(why.contains("E: broken sources"), "{why}");
        let no_index = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            ("apt list", 0, "Listing...\n", ""),
            ("sh -c", 0, "\n1172800\n", ""),
        ]);
        let why = go(check_linux, &no_index).unwrap_err();
        assert!(why.contains("apt update"), "{why}");
    }

    const DNF: &str = "\n\
NetworkManager.x86_64          1:1.48.10-2.el9_5        baseos\n\
kernel-core.x86_64             5.14.0-503.el9           baseos\n\
python3-very-long-name.noarch\n                               2.0-1.el9                appstream\n\
Obsoleting Packages\n\
grub2-tools.x86_64             1:2.06-80.el9            baseos\n";

    const DNF_SEC: &str = "\
RLSA-2025:0001 Important/Sec. NetworkManager-1:1.48.10-2.el9_5.x86_64\n\
RLSA-2025:0002 Moderate/Sec.  kernel-core-5.14.0-503.el9.x86_64\n\
RLSA-2025:0003 Low/Sec.       kernel-core-5.14.0-503.el9.x86_64\n";

    #[test]
    fn dnf_s_updates_are_counted_from_its_cache_only() {
        let r = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            ("dnf -q --cacheonly check-update", 100, DNF, ""),
            (
                "dnf -q --cacheonly updateinfo list --security",
                0,
                DNF_SEC,
                "",
            ),
            ("sh -c", 0, "1000000\n1086400\n", ""),
        ]);
        let want = Found {
            count: 3,
            security: Some(2),
            index: Some(Some(1)),
        };
        assert_eq!(go(check_linux, &r), Ok(want));
        let asked = r.asked.lock().unwrap();
        for c in asked.iter().filter(|c| c.starts_with("dnf")) {
            assert!(c.contains("--cacheonly"), "{c}");
        }
    }

    #[test]
    fn dnf_without_a_cache_or_an_advisory_list_says_so() {
        let none = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            ("dnf -q --cacheonly check-update", 0, "", ""),
            ("dnf -q --cacheonly updateinfo", 1, "", "Error: x\n"),
        ]);
        let found = go(check_linux, &none).unwrap();
        assert_eq!((found.count, found.security), (0, None));
        assert_eq!(found.index, Some(None), "no age");
        let no_cache = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            (
                "dnf",
                1,
                "",
                "Error: Cache-only enabled but no cache for 'baseos'\n",
            ),
        ]);
        let why = go(check_linux, &no_cache).unwrap_err();
        assert!(why.contains("no cache for 'baseos'"), "{why}");
    }

    #[test]
    fn another_system_or_one_without_apt_and_dnf_is_unknown_with_the_reason() {
        let bsd = Fake::new(vec![("uname", 0, "FreeBSD\n", "")]);
        let why = go(check_linux, &bsd).unwrap_err();
        assert!(why.contains("FreeBSD"), "{why}");
        let bare = Fake::new(vec![("uname", 0, "Linux\n", "")]);
        let why = go(check_linux, &bare).unwrap_err();
        assert!(why.contains("apt") && why.contains("dnf"), "{why}");
    }

    #[test]
    fn dnf_that_says_there_are_updates_and_names_none_is_unknown() {
        let r = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            (
                "dnf -q --cacheonly check-update",
                100,
                "Security: kernel is waiting\n",
                "",
            ),
        ]);
        assert!(go(check_linux, &r).is_err());
    }

    /// dnf 5 heads its lists and writes advisories its own way.
    #[test]
    fn dnf5_s_updates_and_advisories_are_read() {
        const UPDATES: &str = "Updating and loading repositories:\nRepositories loaded.\n\
openssl.aarch64      1:3.2.4-1.fc41    updates\n\
vim-minimal.aarch64  2:9.1.1000-1.fc41 updates\n\n\
Obsoleting packages\n  grub2.aarch64 1:2.12-1.fc41 updates\n";
        const ADVISORIES: &str = "\
Name                   Type     Severity  Package                           Issued\n\
FEDORA-2025-1a2b3c4d5e security Important openssl-1:3.2.4-1.fc41.aarch64   2025-01-02 00:11:22\n";
        let r = Fake::new(vec![
            ("uname", 0, "Linux\n", ""),
            ("dnf -q --cacheonly check-update", 100, UPDATES, ""),
            ("dnf -q --cacheonly updateinfo", 0, ADVISORIES, ""),
            ("sh -c", 0, "\n1\n", ""),
        ]);
        let found = go(check_linux, &r).unwrap();
        assert_eq!((found.count, found.security), (2, Some(1)));
    }

    /// The words are about updates, not about the packages window.
    #[test]
    fn a_program_that_is_not_there_is_told_by_its_exit_code() {
        let r = Fake::new(vec![("uname", MISSING_CODE, "", "")]);
        let why = go(check_linux, &r).unwrap_err();
        assert!(why.contains(&MISSING_CODE.to_string()), "{why}");
    }

    const SONOMA: &str = "Software Update Tool\n\nFinding available software\n\
Software Update found the following new or updated software:\n\
* Label: macOS Sonoma 14.6.1-23G93\n\
\tTitle: macOS Sonoma 14.6.1, Version: 14.6.1, Size: 1541234KiB, Recommended: YES, Action: restart, \n\
* Label: Safari17.6VenturaAuto-17.6\n\
\tTitle: Safari, Version: 17.6, Size: 171000KiB, Recommended: YES, \n\
* Label: Command Line Tools for Xcode-15.3\n\
\tTitle: Command Line Tools for Xcode, Version: 15.3, Size: 707000KiB, Recommended: YES, \n";

    const SECURITY: &str = "Software Update Tool\n\nFinding available software\n\
* Label: macOS Background Security Improvement (a)-25C56\n\
\tTitle: macOS Background Security Improvement (a), Version: 26.1 (a), Size: 200000KiB, Recommended: YES, Action: restart, \n\
* Label: macOS Ventura Rapid Security Response 13.4.1 (a)-22F770820d\n\
\tTitle: macOS Rapid Security Response, Version: 13.4.1 (a), Size: 1KiB, \n\
* Label: 2023-003Ventura-13.5\n\
\tTitle: Security Update 2023-003, Version: 13.5, Size: 1KiB, \n\
* Label: macOS Tahoe 26.2-25C56\n\
\tTitle: macOS Tahoe 26.2, Version: 26.2, Size: 1KiB, \n";

    #[test]
    fn softwareupdate_s_entries_are_counted_and_the_security_ones_marked() {
        assert_eq!(parse_softwareupdate(SONOMA), Some((3, 0)));
        assert_eq!(parse_softwareupdate(SECURITY), Some((4, 3)));
        let old = "Software Update Tool\n\n   * macOSUpdCombo10.14.6\n\
\tmacOS Mojave 10.14.6 Security Update ( ), 1K [recommended]\n";
        assert_eq!(parse_softwareupdate(old), Some((1, 1)));
        let none =
            "Software Update Tool\n\nFinding available software\nNo new software available.\n";
        assert_eq!(parse_softwareupdate(none), Some((0, 0)));
        assert_eq!(parse_softwareupdate("Software Update Tool\n"), None);
        assert_eq!(parse_softwareupdate(""), None);
    }

    #[test]
    fn softwareupdate_is_read_from_both_outputs_and_its_failure_is_the_reason() {
        let none = Fake::new(vec![(
            "softwareupdate -l",
            0,
            "Software Update Tool\n\nFinding available software\n",
            "No new software available.\n",
        )]);
        let found = go(check_mac, &none).unwrap();
        assert_eq!(
            (found.count, found.security, found.index),
            (0, Some(0), None)
        );
        let down = Fake::new(vec![(
            "softwareupdate -l",
            1,
            "Software Update Tool\n",
            "Can't connect to the Apple Software Update server\n",
        )]);
        let why = go(check_mac, &down).unwrap_err();
        assert!(why.contains("Apple Software Update"), "{why}");
    }

    #[test]
    fn the_windows_script_searches_and_installs_nothing() {
        let argv = windows_argv();
        assert_eq!(
            argv.iter().take(4).map(String::as_str).collect::<Vec<_>>(),
            [
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand"
            ]
        );
        assert_eq!(argv.len(), 5);
        assert!(WINDOWS_SCRIPT.contains(
            "CreateUpdateSearcher().Search(\"IsInstalled=0 and IsHidden=0 and Type='Software'\")"
        ));
        for no in [
            "CreateUpdateInstaller",
            "CreateUpdateDownloader",
            ".Install(",
            ".Download(",
        ] {
            assert!(!WINDOWS_SCRIPT.contains(no), "{no}");
        }
    }

    #[test]
    fn the_windows_script_s_answer_is_read() {
        assert_eq!(parse_windows("@@hdir:updates\t12\t3\r\n"), Ok((12, 3)));
        let off = parse_windows("@@hdir:error\t80070422\tThe service cannot be started\r\n");
        let off = off.unwrap_err();
        assert!(
            off.contains("Windows Update") && off.contains("80070422"),
            "{off}"
        );
        let other = parse_windows("@@hdir:error\t8024402C\tExc 한글\n").unwrap_err();
        assert!(
            other.contains("Exc 한글") && other.contains("8024402C"),
            "{other}"
        );
        assert!(parse_windows("").is_err());
    }

    #[test]
    fn windows_is_asked_through_the_script_and_limited_mode_is_told() {
        let ok = Fake::new(vec![("powershell", 0, "@@hdir:updates\t1\t0\n", "")]);
        let found = go(check_windows, &ok).unwrap();
        assert_eq!((found.count, found.security), (1, Some(0)));
        let limited = Fake::new(vec![("powershell", 77, "", "")]);
        let why = go(check_windows, &limited).unwrap_err();
        assert!(why.contains("PowerShell"), "{why}");
        assert!(!why.contains("server") && !why.contains("서버"), "{why}");
    }

    /// The real search of this computer (it asks Microsoft; installs nothing).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn the_real_search_answers() {
        let r = crate::packages_run::LocalRunner::system();
        println!("{:?}", check_windows(&r, &AtomicBool::new(false)));
    }
}
