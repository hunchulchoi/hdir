//! Companion TUI & CLI tools helper (`HDIR-456`):
//! - `lazygit` (Git TUI, launchable in a local Git repository)
//! - `lazydocker` (Docker TUI, launchable locally)
//! - `ripgrep` (`rg`, fast CLI content search tool)
//! - `fd` (`fd` / `fdfind`, fast CLI file finder)
//! - `zoxide` (smarter `cd`, used by `hdir`'s `Alt+Z` folder jump)
//!
//! All probing and repository queries run on worker threads via
//! [`crate::packages_run::Runner`] so the UI thread never touches `PATH` or
//! package managers. Installs reuse [`crate::packages_change`] and
//! [`crate::packages_ask`] directly (never constructing ad-hoc shell strings).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::git_run::{self, Trouble};
use crate::i18n::t;
use crate::packages::{self, Kind as PkgKind, Manager, Package};
use crate::packages_ask::{self, Ask, Verb};
use crate::packages_change::Change;
use crate::packages_run::{self, Runner};

/// Specification of one companion tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    /// Candidate executable names to look up in safe search folders (first match wins).
    pub executables: &'static [&'static str],
    /// Whether `Enter` launches this tool interactively when installed.
    pub launchable: bool,
    /// Whether launching requires the active local folder to be a Git repository.
    pub requires_git_repo: bool,
    /// Official install guide URL shown when not available in active repos.
    pub url: &'static str,
    pub desc_ko: &'static str,
    pub desc_en: &'static str,
}

impl ToolSpec {
    pub fn description(&self) -> &'static str {
        t(self.desc_ko, self.desc_en)
    }

    /// Official package ID and kind for a supported system package manager.
    /// Verified against Homebrew (`brew info`), `microsoft/winget-pkgs`,
    /// Debian/Ubuntu (`apt`), and Fedora/EPEL (`dnf`). `None` means no
    /// official package exists in that manager's standard repositories.
    pub fn package_for(&self, manager: Manager) -> Option<(&'static str, PkgKind)> {
        match (self.id, manager) {
            ("lazygit", Manager::Brew) => Some(("lazygit", PkgKind::Formula)),
            ("lazygit", Manager::Winget) => Some(("JesseDuffield.lazygit", PkgKind::Winget)),
            ("lazygit", Manager::Apt) => Some(("lazygit", PkgKind::System)),
            ("lazygit", Manager::Dnf) => Some(("lazygit", PkgKind::System)),

            ("lazydocker", Manager::Brew) => Some(("lazydocker", PkgKind::Formula)),
            ("lazydocker", Manager::Winget) => Some(("JesseDuffield.Lazydocker", PkgKind::Winget)),
            ("lazydocker", Manager::Apt | Manager::Dnf) => None,

            ("rg", Manager::Brew) => Some(("ripgrep", PkgKind::Formula)),
            ("rg", Manager::Winget) => Some(("BurntSushi.ripgrep.MSVC", PkgKind::Winget)),
            ("rg", Manager::Apt | Manager::Dnf) => Some(("ripgrep", PkgKind::System)),

            ("fd", Manager::Brew) => Some(("fd", PkgKind::Formula)),
            ("fd", Manager::Winget) => Some(("sharkdp.fd", PkgKind::Winget)),
            ("fd", Manager::Apt | Manager::Dnf) => Some(("fd-find", PkgKind::System)),

            ("zoxide", Manager::Brew) => Some(("zoxide", PkgKind::Formula)),
            ("zoxide", Manager::Winget) => Some(("ajeetdsouza.zoxide", PkgKind::Winget)),
            ("zoxide", Manager::Apt | Manager::Dnf) => Some(("zoxide", PkgKind::System)),

            (_, Manager::Npm) => None,
            _ => None,
        }
    }
}

/// Curated list of 5 single-binary companion tools.
pub const TOOLS: [ToolSpec; 5] = [
    ToolSpec {
        id: "lazygit",
        display_name: "lazygit",
        executables: &["lazygit"],
        launchable: true,
        requires_git_repo: true,
        url: "https://github.com/jesseduffield/lazygit#installation",
        desc_ko: "Git TUI (Enter로 현재 저장소에서 실행)",
        desc_en: "Git TUI (Enter to run in this repo)",
    },
    ToolSpec {
        id: "lazydocker",
        display_name: "lazydocker",
        executables: &["lazydocker"],
        launchable: true,
        requires_git_repo: false,
        url: "https://github.com/jesseduffield/lazydocker#installation",
        desc_ko: "Docker TUI (Enter로 실행)",
        desc_en: "Docker TUI (Enter to run)",
    },
    ToolSpec {
        id: "rg",
        display_name: "ripgrep (rg)",
        executables: &["rg"],
        launchable: false,
        requires_git_repo: false,
        url: "https://github.com/BurntSushi/ripgrep#installation",
        desc_ko: "명령줄에서 쓰는 빠른 내용 검색 도구",
        desc_en: "Fast CLI content search tool",
    },
    ToolSpec {
        id: "fd",
        display_name: "fd",
        executables: &["fd", "fdfind"],
        launchable: false,
        requires_git_repo: false,
        url: "https://github.com/sharkdp/fd#installation",
        desc_ko: "명령줄에서 쓰는 빠른 파일 찾기 도구",
        desc_en: "Fast CLI file finder",
    },
    ToolSpec {
        id: "zoxide",
        display_name: "zoxide",
        executables: &["zoxide"],
        launchable: false,
        requires_git_repo: false,
        url: "https://github.com/ajeetdsouza/zoxide#installation",
        desc_ko: "폴더 점프(Alt+Z)에 함께 쓰는 이동 도구",
        desc_en: "Smarter cd used with folder jump (Alt+Z)",
    },
];

/// Probed installation status of one companion tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStatus {
    pub spec: &'static ToolSpec,
    /// Full path to the executable if found.
    pub found: Option<PathBuf>,
    /// Matched executable name (e.g. `"fdfind"` on Debian/Ubuntu).
    pub found_name: Option<&'static str>,
}

/// Result of checking whether a tool's package is available in the active
/// OS package manager's repositories before showing the install dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoCheck {
    /// Package exists in the active repository; ready to ask confirmation.
    Ready(Box<Ask>),
    /// Package is not available in the active repository (or no system manager).
    NotInRepo {
        manager: Option<Manager>,
        /// True on RHEL/Rocky/Alma/CentOS with `dnf` for packages living in EPEL.
        epel_hint: bool,
        url: &'static str,
    },
    /// Could not query the repository (offline, timeout, or manager error).
    QueryFailed(String),
}

/// Probe all companion tools and detect the primary system package manager
/// (skipping `npm`). Worker thread only.
pub fn probe_all(runner: &dyn Runner, cancel: &AtomicBool) -> (Vec<ToolStatus>, Option<Manager>) {
    let manager = runner.managers(cancel).ok().and_then(|list| {
        list.into_iter().find(|m| {
            matches!(
                m,
                Manager::Brew | Manager::Apt | Manager::Dnf | Manager::Winget
            )
        })
    });
    let statuses = TOOLS
        .iter()
        .map(|spec| {
            let mut found = None;
            let mut found_name = None;
            for &exe in spec.executables {
                if let Some(p) = runner.find_program(exe) {
                    found = Some(p);
                    found_name = Some(exe);
                    break;
                }
            }
            ToolStatus {
                spec,
                found,
                found_name,
            }
        })
        .collect();
    (statuses, manager)
}

/// Whether `/etc/os-release` identifies an RHEL-family distro where `ripgrep`,
/// `fd-find`, and `zoxide` live in EPEL rather than the base repos.
pub fn is_rhel_like_os_release(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for line in lower.lines() {
        let rest = line
            .strip_prefix("id=")
            .or_else(|| line.strip_prefix("id_like="));
        if let Some(val) = rest {
            let clean = val.trim().trim_matches('"');
            for tok in clean.split_whitespace() {
                if matches!(tok, "rhel" | "rocky" | "almalinux" | "centos" | "ol") {
                    return true;
                }
            }
        }
    }
    false
}

fn is_rhel_family() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .is_some_and(|s| is_rhel_like_os_release(&s))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Query the active package manager for `spec` and, if present in the active
/// repositories, prepare a [`packages_ask::Ask`] via the exact same path as
/// the packages window. Worker thread only.
pub fn check_install(
    runner: &dyn Runner,
    manager: Option<Manager>,
    spec: &'static ToolSpec,
    offline: bool,
    cancel: &AtomicBool,
) -> RepoCheck {
    check_install_with_rhel(runner, manager, spec, offline, is_rhel_family(), cancel)
}

pub(crate) fn check_install_with_rhel(
    runner: &dyn Runner,
    manager: Option<Manager>,
    spec: &'static ToolSpec,
    offline: bool,
    rhel_like: bool,
    cancel: &AtomicBool,
) -> RepoCheck {
    if offline {
        return RepoCheck::QueryFailed(crate::config::offline_msg(t(
            "오프라인 모드에서는 도구를 설치할 수 없음",
            "Cannot install tools in offline mode",
        )));
    }
    let Some(mgr) = manager else {
        return RepoCheck::NotInRepo {
            manager: None,
            epel_hint: false,
            url: spec.url,
        };
    };
    let Some((pkg_id, kind)) = spec.package_for(mgr) else {
        return RepoCheck::NotInRepo {
            manager: Some(mgr),
            epel_hint: false,
            url: spec.url,
        };
    };

    let results = match packages_run::search(runner, mgr, pkg_id, cancel) {
        Ok(r) => r,
        Err(e) => return RepoCheck::QueryFailed(e.message()),
    };

    let matched = results.found.into_iter().find(|f| match mgr {
        Manager::Winget => f.id.eq_ignore_ascii_case(pkg_id),
        Manager::Dnf => crate::packages_search::strip_dnf_arch(&f.id) == pkg_id && f.kind == kind,
        _ => f.id == pkg_id && f.kind == kind,
    });

    let Some(found) = matched else {
        if mgr == Manager::Apt
            && let Some(note) = packages_run::apt_missing_index_note(runner, cancel)
        {
            return RepoCheck::QueryFailed(note);
        }
        let epel_hint =
            mgr == Manager::Dnf && rhel_like && matches!(spec.id, "rg" | "fd" | "zoxide");
        return RepoCheck::NotInRepo {
            manager: Some(mgr),
            epel_hint,
            url: spec.url,
        };
    };

    let (install_id, install_name) = if mgr == Manager::Dnf {
        (pkg_id.to_string(), pkg_id.to_string())
    } else {
        (found.id, found.name)
    };
    let usable = match mgr {
        Manager::Brew => packages::valid_brew_name(&install_id),
        Manager::Apt => packages::valid_apt_name(&install_id),
        Manager::Dnf => packages::valid_dnf_name(&install_id),
        Manager::Winget => crate::packages_winget::valid_id(&install_id),
        Manager::Npm => false,
    };
    let pkg = Package {
        name: install_name,
        id: install_id,
        kind: found.kind,
        installed: String::new(),
        available: None,
        description: found.description,
        pinned: false,
        usable,
        versions_of_id: 1,
        requested: true,
    };
    let change = Change::Install(vec![pkg]);
    match packages_ask::work_out(runner, mgr, Verb::Install, &change, cancel, None, offline) {
        Ok(ask) => RepoCheck::Ready(Box::new(ask)),
        Err(why) => RepoCheck::QueryFailed(why.join(" · ")),
    }
}

/// Format the user-facing notice when a tool is not available in the active
/// package manager's repositories.
pub fn not_in_repo_notice(spec: &ToolSpec, manager: Option<Manager>, epel_hint: bool) -> String {
    let name = spec.display_name;
    let url = spec.url;
    if epel_hint {
        crate::tr!(
            "{name}: 기본 dnf 저장소에 없음 (EPEL에 있음) · 공식 안내: {url}",
            "{name}: not in base dnf repos (available in EPEL) · Guide: {url}"
        )
    } else if let Some(m) = manager {
        let mname = m.name();
        crate::tr!(
            "{name}: {mname} 저장소에 없음 · 공식 안내: {url}",
            "{name}: not in {mname} repos · Guide: {url}"
        )
    } else {
        crate::tr!(
            "{name}: 지원하는 패키지 관리자 없음 · 공식 안내: {url}",
            "{name}: no supported package manager · Guide: {url}"
        )
    }
}

/// Verify on a worker thread that `dir` is inside a Git repository before
/// launching `lazygit` (so `lazygit` never prompts to create a new repo).
pub fn check_git_repo(
    git_reader: &git_run::Reader,
    dir: &Path,
    config_dir: Option<&Path>,
) -> Result<(), String> {
    let trusted = config_dir
        .map(|c| crate::git_trust::load(c, crate::git_trust::Kind::Look))
        .unwrap_or_default();
    match git_reader.open(dir, &|seal| trusted.contains(seal), &|| false) {
        Ok(_) => Ok(()),
        Err(Trouble::Settings(refused)) => {
            let msg = if refused.ask.is_some() {
                t(
                    "이 저장소의 git 설정이 명령을 실행할 수 있음: Git 창(\\ x g)에서 한 번 확인한 뒤 열 수 있음",
                    "This repository's git config may run commands: inspect it in the Git window (\\ x g) once first",
                )
            } else {
                t(
                    "이 저장소의 git 설정 때문에 hdir에서는 열지 않음",
                    "Not opened from hdir because of this repository's git config",
                )
            };
            Err(msg.into())
        }
        Err(Trouble::NotRepo | Trouble::NoWorkTree) => Err(t(
            "Git 저장소가 아니라 lazygit을 열지 않음",
            "Not a Git repository: lazygit not started",
        )
        .into()),
        Err(Trouble::NoGit) => Err(t("git을 찾을 수 없음", "git not found").into()),
        Err(e) => Err(e.text()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages_run::fake::{Fake, out};

    #[test]
    fn probe_all_finds_fdfind_alias_and_skips_npm() {
        let fake = Fake::brew(&[], &[]);
        *fake.managers.lock().unwrap() = Ok(vec![Manager::Npm, Manager::Apt]);
        fake.set_program("fdfind", "/usr/bin/fdfind");
        fake.set_program("rg", "/usr/bin/rg");

        let (statuses, mgr) = probe_all(&*fake, &AtomicBool::new(false));
        assert_eq!(mgr, Some(Manager::Apt));
        let fd = statuses.iter().find(|s| s.spec.id == "fd").unwrap();
        assert_eq!(fd.found.as_deref(), Some(Path::new("/usr/bin/fdfind")));
        assert_eq!(fd.found_name, Some("fdfind"));

        let rg = statuses.iter().find(|s| s.spec.id == "rg").unwrap();
        assert_eq!(rg.found.as_deref(), Some(Path::new("/usr/bin/rg")));
        assert_eq!(rg.found_name, Some("rg"));

        let lg = statuses.iter().find(|s| s.spec.id == "lazygit").unwrap();
        assert!(lg.found.is_none());
    }

    #[test]
    fn check_install_distinguishes_found_not_in_repo_epel_and_query_error() {
        let no = AtomicBool::new(false);
        let lg = TOOLS.iter().find(|t| t.id == "lazygit").unwrap();
        let rg = TOOLS.iter().find(|t| t.id == "rg").unwrap();

        // 1. Present in brew repo -> Ready(Ask) with `brew install --formula -- lazygit`
        let fake = Fake::brew(&[], &[]);
        *fake.found.lock().unwrap() = out(0, "lazygit\n", "");
        let res = check_install_with_rhel(&*fake, Some(Manager::Brew), lg, false, false, &no);
        let RepoCheck::Ready(ask) = res else {
            panic!("expected Ready, got {res:?}");
        };
        assert_eq!(ask.verb, Verb::Install);
        assert!(
            ask.steps
                .commands
                .iter()
                .any(|c| c.iter().any(|w| w == "lazygit")),
            "{:?}",
            ask.steps.commands
        );

        // 2. Not in apt repo (empty search output, index present) -> NotInRepo with official URL
        let fake_apt = Fake::brew(&[], &[]);
        *fake_apt.managers.lock().unwrap() = Ok(vec![Manager::Apt]);
        *fake_apt.found.lock().unwrap() = out(0, "", "");
        let res = check_install_with_rhel(&*fake_apt, Some(Manager::Apt), lg, false, false, &no);
        assert!(matches!(
            res,
            RepoCheck::NotInRepo {
                manager: Some(Manager::Apt),
                epel_hint: false,
                ..
            }
        ));

        // 3. Rocky/RHEL dnf without EPEL -> NotInRepo with epel_hint = true
        let fake_dnf = Fake::brew(&[], &[]);
        *fake_dnf.managers.lock().unwrap() = Ok(vec![Manager::Dnf]);
        *fake_dnf.found.lock().unwrap() = out(1, "", "No matches found");
        let res = check_install_with_rhel(&*fake_dnf, Some(Manager::Dnf), rg, false, true, &no);
        assert!(matches!(
            res,
            RepoCheck::NotInRepo {
                manager: Some(Manager::Dnf),
                epel_hint: true,
                ..
            }
        ));

        // 4. Query failure (error exit code) -> QueryFailed (never "NotInRepo"!)
        *fake_dnf.found.lock().unwrap() = out(1, "", "Error: Failed to download metadata");
        let res = check_install_with_rhel(&*fake_dnf, Some(Manager::Dnf), rg, false, true, &no);
        assert!(matches!(res, RepoCheck::QueryFailed(_)), "{res:?}");

        // 5. Offline mode -> QueryFailed without calling runner
        let before = fake.asked();
        let res = check_install_with_rhel(&*fake, Some(Manager::Brew), lg, true, false, &no);
        assert!(matches!(res, RepoCheck::QueryFailed(_)), "{res:?}");
        assert_eq!(fake.asked(), before);
    }

    #[test]
    fn dnf_search_matches_arch_suffix_for_dnf4_and_dnf5_and_rejects_debuginfo() {
        let no = AtomicBool::new(false);
        let rg = TOOLS.iter().find(|t| t.id == "rg").unwrap();
        let fd = TOOLS.iter().find(|t| t.id == "fd").unwrap();

        let fake_dnf = Fake::brew(&[], &[]);
        *fake_dnf.managers.lock().unwrap() = Ok(vec![Manager::Dnf]);

        // dnf 4 format (` : `) with `.i686` before `.x86_64` -> Ready using bare `ripgrep` (lets dnf pick host arch)
        *fake_dnf.found.lock().unwrap() = out(
            0,
            "ripgrep-debuginfo.x86_64 : Debug info for ripgrep\nripgrep.i686 : Line oriented search tool\nripgrep.x86_64 : Line oriented search tool\n",
            "",
        );
        let res = check_install_with_rhel(&*fake_dnf, Some(Manager::Dnf), rg, false, true, &no);
        let RepoCheck::Ready(ask) = res else {
            panic!("expected Ready for dnf4 ripgrep, got {res:?}");
        };
        assert!(
            ask.steps
                .commands
                .iter()
                .any(|c| c.iter().any(|w| w == "ripgrep")),
            "{:?}",
            ask.steps.commands
        );
        assert!(
            !ask.steps.commands.iter().any(|c| c
                .iter()
                .any(|w| w.contains(".i686") || w.contains(".x86_64"))),
            "dnf install must use bare package name: {:?}",
            ask.steps.commands
        );

        // dnf 5 format (`\t`) with `.aarch64` suffix -> Ready using bare `fd-find`
        *fake_dnf.found.lock().unwrap() = out(
            0,
            "Matched fields: name, summary\nfd-find.aarch64\tSimple, fast alternative to find\n",
            "",
        );
        let res = check_install_with_rhel(&*fake_dnf, Some(Manager::Dnf), fd, false, true, &no);
        let RepoCheck::Ready(ask) = res else {
            panic!("expected Ready for dnf5 fd-find.aarch64, got {res:?}");
        };
        assert!(
            ask.steps
                .commands
                .iter()
                .any(|c| c.iter().any(|w| w == "fd-find")),
            "{:?}",
            ask.steps.commands
        );
        assert!(
            !ask.steps
                .commands
                .iter()
                .any(|c| c.iter().any(|w| w.contains(".aarch64"))),
            "dnf install must use bare fd-find: {:?}",
            ask.steps.commands
        );

        // Only debuginfo present -> must NOT match ripgrep!
        *fake_dnf.found.lock().unwrap() =
            out(0, "ripgrep-debuginfo.x86_64 : Debug info for ripgrep\n", "");
        let res = check_install_with_rhel(&*fake_dnf, Some(Manager::Dnf), rg, false, true, &no);
        assert!(
            matches!(
                res,
                RepoCheck::NotInRepo {
                    manager: Some(Manager::Dnf),
                    epel_hint: true,
                    ..
                }
            ),
            "debuginfo must not match ripgrep: {res:?}"
        );
    }

    #[test]
    fn apt_missing_index_reports_query_failed_instead_of_not_in_repo() {
        struct MissingAptIndex(std::sync::Arc<Fake>);
        impl Runner for MissingAptIndex {
            fn run(
                &self,
                argv: &[String],
                limit: std::time::Duration,
                cancel: &AtomicBool,
            ) -> crate::session::CmdOutput {
                if argv.first().map(String::as_str) == Some("sh") {
                    // parse_apt_index treats "0\n<now>\n" as missing index
                    return out(0, "0\n200\n", "");
                }
                self.0.run(argv, limit, cancel)
            }
            fn managers(
                &self,
                cancel: &AtomicBool,
            ) -> Result<Vec<Manager>, crate::packages::PackagesError> {
                self.0.managers(cancel)
            }
            fn find_program(&self, program: &str) -> Option<PathBuf> {
                self.0.find_program(program)
            }
            fn host(&self) -> Option<String> {
                None
            }
        }

        let fake = Fake::brew(&[], &[]);
        *fake.managers.lock().unwrap() = Ok(vec![Manager::Apt]);
        *fake.found.lock().unwrap() = out(0, "", "");
        let runner = MissingAptIndex(fake);
        let rg = TOOLS.iter().find(|t| t.id == "rg").unwrap();
        let res = check_install_with_rhel(
            &runner,
            Some(Manager::Apt),
            rg,
            false,
            false,
            &AtomicBool::new(false),
        );
        match res {
            RepoCheck::QueryFailed(msg) => {
                assert!(
                    msg.contains("색인") || msg.contains("index"),
                    "expected missing apt index note: {msg}"
                );
            }
            other => panic!("expected QueryFailed for missing apt index, got {other:?}"),
        }
    }

    #[test]
    fn check_git_repo_handles_ok_not_repo_untrusted_trusted_elsewhere_and_errors() {
        use crate::git_run::{Reader, Run, Trouble};
        use crate::gitstat::{Done, RunError};

        fn fake_reader(
            f: impl Fn(&[&str]) -> Result<Done, RunError> + Send + Sync + 'static,
        ) -> Reader {
            let run: Run = std::sync::Arc::new(move |args, _, _| {
                let owned: Vec<String> = args
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect();
                let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                f(&refs)
            });
            Reader::new(run, None)
        }

        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().to_string_lossy().into_owned();
        let git_dir = dir.path().join(".git").to_string_lossy().into_owned();

        // 1. Clean repo -> Ok(())
        let (top1, gd1) = (top.clone(), git_dir.clone());
        let ok_reader = fake_reader(move |args| {
            if args.contains(&"--show-toplevel") {
                return Ok(Done {
                    code: Some(0),
                    out: format!("true\n{top1}\n{gd1}\n").into_bytes(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            Ok(Done {
                code: Some(0),
                out: Vec::new(),
                err: Vec::new(),
                truncated: false,
            })
        });
        assert_eq!(check_git_repo(&ok_reader, dir.path(), None), Ok(()));

        // 2. Not a git repo -> Err with "Git 저장소" / "Not a Git repository"
        let not_repo = fake_reader(|_| {
            Ok(Done {
                code: Some(128),
                out: Vec::new(),
                err: b"fatal: not a git repository".to_vec(),
                truncated: false,
            })
        });
        let err = check_git_repo(&not_repo, dir.path(), None).unwrap_err();
        assert!(
            err.contains("Git 저장소") || err.contains("Not a Git repository"),
            "{err}"
        );

        // 3. Untrusted repo settings (core.fsmonitor) -> MUST be refused with Git window guidance
        let (top3, gd3) = (top.clone(), git_dir.clone());
        let dangerous_config = b"local\0core.fsmonitor\n/tmp/evil.sh\0";
        let settings_reader = fake_reader(move |args| {
            if args.contains(&"--show-toplevel") {
                return Ok(Done {
                    code: Some(0),
                    out: format!("true\n{top3}\n{gd3}\n").into_bytes(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            if args.contains(&"--list") {
                return Ok(Done {
                    code: Some(0),
                    out: dangerous_config.to_vec(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            if args.contains(&"--get-regexp") {
                return Ok(Done {
                    code: Some(1),
                    out: Vec::new(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            Ok(Done {
                code: Some(0),
                out: Vec::new(),
                err: Vec::new(),
                truncated: false,
            })
        });
        let cfg_dir = tempfile::tempdir().unwrap();
        let err = check_git_repo(&settings_reader, dir.path(), Some(cfg_dir.path())).unwrap_err();
        assert!(
            err.contains("\\ x g"),
            "expected Git window guidance for unsafe settings: {err}"
        );

        // 4. Same repo AFTER trusting in git_trust -> Ok(())
        let refused = crate::gitstat::refused_settings(dangerous_config);
        assert!(!refused.is_empty());
        let seal = crate::git_trust::Seal::of(Path::new(&git_dir), &refused);
        crate::git_trust::remember(
            cfg_dir.path(),
            crate::git_trust::Kind::Look,
            Path::new(&git_dir),
            &seal,
        )
        .unwrap();
        assert_eq!(
            check_git_repo(&settings_reader, dir.path(), Some(cfg_dir.path())),
            Ok(())
        );

        // 4b. Un-trustable settings (truncated config -> Refused.ask == None) -> dead-end notice without Git window hint
        let (top4b, gd4b) = (top.clone(), git_dir.clone());
        let truncated_reader = fake_reader(move |args| {
            if args.contains(&"--show-toplevel") {
                return Ok(Done {
                    code: Some(0),
                    out: format!("true\n{top4b}\n{gd4b}\n").into_bytes(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            if args.contains(&"--list") {
                return Ok(Done {
                    code: Some(0),
                    out: Vec::new(),
                    err: Vec::new(),
                    truncated: true,
                });
            }
            Ok(Done {
                code: Some(0),
                out: Vec::new(),
                err: Vec::new(),
                truncated: false,
            })
        });
        let err = check_git_repo(&truncated_reader, dir.path(), None).unwrap_err();
        assert!(
            err.contains("hdir에서는 열지 않음") || err.contains("Not opened from hdir"),
            "expected non-trustable refusal: {err}"
        );
        assert!(
            !err.contains("\\ x g"),
            "must not point to Git window: {err}"
        );

        // 5. Elsewhere (probe returns another top-level than found_at) -> Err(Trouble::Elsewhere.text())
        let (top5, gd5) = (top.clone(), git_dir.clone());
        let elsewhere_calls = std::sync::atomic::AtomicUsize::new(0);
        let elsewhere_reader = fake_reader(move |args| {
            if args.contains(&"--show-toplevel") {
                let n = elsewhere_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let reported = if n == 0 {
                    format!("true\n{top5}\n{gd5}\n")
                } else {
                    format!("true\n{top5}\n{gd5}-other\n")
                };
                return Ok(Done {
                    code: Some(0),
                    out: reported.into_bytes(),
                    err: Vec::new(),
                    truncated: false,
                });
            }
            Ok(Done {
                code: Some(0),
                out: Vec::new(),
                err: Vec::new(),
                truncated: false,
            })
        });
        let err = check_git_repo(&elsewhere_reader, dir.path(), None).unwrap_err();
        assert_eq!(err, Trouble::Elsewhere(dir.path().to_path_buf()).text());

        // 6. Generic Trouble (e.g. TimedOut) -> Err(e.text())
        let timed_out = fake_reader(|_| Err(RunError::TimedOut));
        assert_eq!(
            check_git_repo(&timed_out, dir.path(), None).unwrap_err(),
            Trouble::TimedOut.text()
        );
    }

    #[test]
    fn rhel_os_release_detection() {
        assert!(is_rhel_like_os_release(
            "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n"
        ));
        assert!(!is_rhel_like_os_release("ID=fedora\nVERSION_ID=45\n"));
        assert!(!is_rhel_like_os_release("ID=ubuntu\nID_LIKE=debian\n"));
    }
}
