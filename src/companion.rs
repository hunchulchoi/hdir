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

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::assoc::RunMode;
use crate::git_run::{self, Trouble};
use crate::i18n::t;
use crate::packages::{self, Kind as PkgKind, Manager, Package};
use crate::packages_ask::{self, Ask, Verb};
use crate::packages_change::Change;
use crate::packages_run::{self, Runner};
use crate::platform::os_bytes;

/// Maximum number of `[[programs]]` entries accepted from `config.toml`.
pub const MAX_USER_PROGRAMS: usize = 50;

/// One piece of a validated argument template for a user-registered program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgPart {
    Literal(String),
    Dir,
    File,
    Name,
}

/// A pre-parsed argument template: guaranteed single-pass expansion (values
/// substituted for `{dir}`, `{file}`, `{name}` are never re-scanned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgTemplate {
    pub parts: Vec<ArgPart>,
}

impl ArgTemplate {
    pub fn needs_cursor(&self) -> bool {
        self.parts
            .iter()
            .any(|p| matches!(p, ArgPart::File | ArgPart::Name))
    }

    fn starts_with_name(&self) -> bool {
        for part in &self.parts {
            match part {
                ArgPart::Literal(s) if s.is_empty() => continue,
                ArgPart::Name => return true,
                _ => return false,
            }
        }
        false
    }
}

/// One user-registered program from `[[programs]]` in `config.toml` (`HDIR-468`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserProgram {
    pub name: String,
    /// Bare executable name or resolved absolute path (tilde already expanded).
    pub program: PathBuf,
    pub args: Vec<ArgTemplate>,
    pub mode: RunMode,
    pub desc: String,
    pub needs_cursor: bool,
}

/// Parse one argument template in a single pass.
/// Recognizes `{dir}`, `{file}`, `{name}` (stem without extension), and
/// literal `{{` / `}}`. Any unknown placeholder or unmatched brace returns `Err`.
pub fn parse_arg_template(input: &str) -> Result<ArgTemplate, String> {
    if input.contains('\0') {
        return Err(t("인자에 널 문자를 쓸 수 없음", "NUL is not allowed in args").into());
    }
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{{") {
            lit.push('{');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("}}") {
            lit.push('}');
            rest = after;
        } else if let Some(after_open) = rest.strip_prefix('{') {
            let Some(end) = after_open.find('}') else {
                return Err(crate::tr!(
                    "짝이 맞지 않는 '{{': {input}",
                    "unmatched '{{': {input}"
                ));
            };
            let token = &after_open[..end];
            if token.contains('{') {
                return Err(crate::tr!(
                    "짝이 맞지 않는 '{{': {input}",
                    "unmatched '{{': {input}"
                ));
            }
            let part = match token {
                "dir" => ArgPart::Dir,
                "file" => ArgPart::File,
                "name" => ArgPart::Name,
                other => {
                    return Err(crate::tr!(
                        "알 수 없는 자리표시자 '{{{other}}}'",
                        "unknown placeholder '{{{other}}}'"
                    ));
                }
            };
            if !lit.is_empty() {
                parts.push(ArgPart::Literal(std::mem::take(&mut lit)));
            }
            parts.push(part);
            rest = &after_open[end + 1..];
        } else if rest.starts_with('}') {
            return Err(crate::tr!(
                "짝이 맞지 않는 '}}': {input}",
                "unmatched '}}': {input}"
            ));
        } else {
            let ch = rest.chars().next().unwrap();
            lit.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    if !lit.is_empty() || parts.is_empty() {
        parts.push(ArgPart::Literal(lit));
    }
    Ok(ArgTemplate { parts })
}

/// Reject Windows verbatim (`\\?\`) paths and trailing dot/space alias names,
/// matching F4 / file associations.
pub fn check_windows_path(path: &Path) -> Result<(), String> {
    crate::platform::plain_only(path)?;
    if cfg!(windows) && path.to_string_lossy().starts_with(r"\\?\") {
        return Err(crate::tr!(
            "\\\\?\\ 경로는 외부 프로그램으로 넘길 수 없음: {}",
            "Cannot pass a \\\\?\\ path to an external program: {}",
            path.display()
        ));
    }
    Ok(())
}

/// Expand validated argument templates once into `OsString` arguments.
/// Preserves spaces, quotes, newlines, and non-UTF-8 bytes; rejects `{name}`
/// arguments that would begin with `-` (option injection).
pub fn expand_args(
    templates: &[ArgTemplate],
    cwd: &Path,
    cursor_file: Option<&Path>,
) -> Result<Vec<OsString>, String> {
    let mut out = Vec::with_capacity(templates.len());
    for tmpl in templates {
        let mut arg = OsString::new();
        for part in &tmpl.parts {
            match part {
                ArgPart::Literal(s) => arg.push(s),
                ArgPart::Dir => {
                    check_windows_path(cwd)?;
                    arg.push(cwd.as_os_str());
                }
                ArgPart::File => {
                    let Some(file) = cursor_file else {
                        return Err(t(
                            "커서에 파일이나 폴더가 없어 실행하지 않음",
                            "No file or folder at the cursor: not started",
                        )
                        .into());
                    };
                    check_windows_path(file)?;
                    arg.push(file.as_os_str());
                }
                ArgPart::Name => {
                    let Some(file) = cursor_file else {
                        return Err(t(
                            "커서에 파일이나 폴더가 없어 실행하지 않음",
                            "No file or folder at the cursor: not started",
                        )
                        .into());
                    };
                    check_windows_path(file)?;
                    let Some(stem) = file.file_stem() else {
                        return Err(t(
                            "커서 항목의 이름을 알 수 없어 실행하지 않음",
                            "Cannot read item name at cursor: not started",
                        )
                        .into());
                    };
                    arg.push(stem);
                }
            }
        }
        if tmpl.starts_with_name() && os_bytes(&arg).starts_with(b"-") {
            return Err(t(
                "이름이 '-'로 시작해 옵션으로 읽힐 수 있어 실행하지 않음",
                "Name starts with '-' and could be read as an option: not started",
            )
            .into());
        }
        out.push(arg);
    }
    Ok(out)
}

fn named_program(path: &Path) -> bool {
    path.file_name() == Some(path.as_os_str())
}

/// Strip all control characters (including ANSI escapes, newlines, tabs) and
/// Unicode BiDi override/isolate controls before storing or drawing
/// user-supplied names and descriptions.
pub(crate) fn strip_controls(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

/// Parse `[[programs]]` from `config.toml` leniently, collecting warnings for
/// invalid entries without breaking the rest of the config.
pub fn resolve_programs(value: Option<&toml::Value>) -> (Vec<UserProgram>, Vec<String>) {
    let Some(value) = value else {
        return (Vec::new(), Vec::new());
    };
    let Some(items) = value.as_array() else {
        return (
            Vec::new(),
            vec![
                t(
                    "config: [[programs]]는 배열이어야 함",
                    "config: [[programs]] must be an array",
                )
                .into(),
            ],
        );
    };
    let mut warnings = Vec::new();
    if items.len() > MAX_USER_PROGRAMS {
        warnings.push(crate::tr!(
            "config: [[programs]]는 최대 {MAX_USER_PROGRAMS}개까지 등록할 수 있음 (앞의 {MAX_USER_PROGRAMS}개만 사용)",
            "config: [[programs]] accepts at most {MAX_USER_PROGRAMS} entries (keeping the first {MAX_USER_PROGRAMS})"
        ));
    }
    let mut out = Vec::new();
    for (idx, item) in items.iter().take(MAX_USER_PROGRAMS).enumerate() {
        let n = idx + 1;
        let Some(table) = item.as_table() else {
            warnings.push(crate::tr!(
                "config: programs[{n}]는 테이블이어야 함, 건너뜀",
                "config: programs[{n}] must be a table, skipped"
            ));
            continue;
        };
        for key in table.keys() {
            if !matches!(
                key.as_str(),
                "name" | "program" | "args" | "background" | "wait" | "desc"
            ) {
                warnings.push(crate::tr!(
                    "config: programs[{n}]의 알 수 없는 키 '{key}' 무시",
                    "config: unknown key '{key}' in programs[{n}], ignored"
                ));
            }
        }
        let raw_program = match table.get("program").and_then(toml::Value::as_str) {
            Some(s) if !s.trim().is_empty() && !s.chars().any(char::is_control) => s.trim(),
            _ => {
                warnings.push(crate::tr!(
                    "config: programs[{n}].program은 비어 있지 않은 문자열이어야 함, 건너뜀",
                    "config: programs[{n}].program must be a non-empty string, skipped"
                ));
                continue;
            }
        };
        let expanded = crate::places::expand_tilde(raw_program);
        let valid_path = expanded.is_absolute()
            || (expanded.components().count() == 1 && named_program(&expanded));
        if !valid_path {
            warnings.push(crate::tr!(
                "config: programs[{n}].program은 이름 하나, 절대 경로 또는 ~/ 경로여야 함, 건너뜀",
                "config: programs[{n}].program must be a bare name, absolute path, or ~/ path, skipped"
            ));
            continue;
        }
        if let Err(why) = check_windows_path(&expanded) {
            warnings.push(format!("config: programs[{n}]: {why}"));
            continue;
        }

        let fallback_name = || {
            let cleaned = strip_controls(
                expanded
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(raw_program),
            );
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                raw_program.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let name = match table.get("name") {
            None => fallback_name(),
            Some(toml::Value::String(s)) => {
                let cleaned = strip_controls(s.trim());
                let trimmed = cleaned.trim();
                if trimmed.is_empty() {
                    warnings.push(crate::tr!(
                        "config: programs[{n}].name은 비어 있지 않은 문자열이어야 함, program 이름 사용",
                        "config: programs[{n}].name must be a non-empty string, using program name"
                    ));
                    fallback_name()
                } else {
                    trimmed.to_string()
                }
            }
            Some(_) => {
                warnings.push(crate::tr!(
                    "config: programs[{n}].name은 비어 있지 않은 문자열이어야 함, program 이름 사용",
                    "config: programs[{n}].name must be a non-empty string, using program name"
                ));
                fallback_name()
            }
        };
        let desc = match table.get("desc") {
            None => String::new(),
            Some(toml::Value::String(s)) => strip_controls(s.trim()),
            Some(_) => {
                warnings.push(crate::tr!(
                    "config: programs[{n}].desc는 문자열이어야 함, 비워 둠",
                    "config: programs[{n}].desc must be a string, ignored"
                ));
                String::new()
            }
        };
        let background = match table.get("background") {
            None => false,
            Some(toml::Value::Boolean(b)) => *b,
            Some(_) => {
                warnings.push(crate::tr!(
                    "config: programs[{n}].background는 true/false여야 함, false 사용",
                    "config: programs[{n}].background must be true or false, using false"
                ));
                false
            }
        };
        let wait = match table.get("wait") {
            None => false,
            Some(toml::Value::Boolean(b)) => *b,
            Some(_) => {
                warnings.push(crate::tr!(
                    "config: programs[{n}].wait는 true/false여야 함, false 사용",
                    "config: programs[{n}].wait must be true or false, using false"
                ));
                false
            }
        };
        if wait && background {
            warnings.push(crate::tr!(
                "config: programs[{n}]에 wait와 background가 모두 true임, wait 우선 적용",
                "config: programs[{n}] has both wait and background true, wait takes precedence"
            ));
        }
        let mode = if wait {
            RunMode::Wait
        } else if background {
            RunMode::Background
        } else {
            RunMode::Foreground
        };

        let mut args = Vec::new();
        let mut args_ok = true;
        if let Some(raw_args) = table.get("args") {
            let Some(arr) = raw_args.as_array() else {
                warnings.push(crate::tr!(
                    "config: programs[{n}].args는 문자열 배열이어야 함, 건너뜀",
                    "config: programs[{n}].args must be an array of strings, skipped"
                ));
                continue;
            };
            for arg_val in arr {
                let Some(s) = arg_val.as_str() else {
                    warnings.push(crate::tr!(
                        "config: programs[{n}].args 원소는 문자열이어야 함, 건너뜀",
                        "config: programs[{n}].args elements must be strings, skipped"
                    ));
                    args_ok = false;
                    break;
                };
                match parse_arg_template(s) {
                    Ok(t) => args.push(t),
                    Err(why) => {
                        warnings.push(format!("config: programs[{n}].args: {why}"));
                        args_ok = false;
                        break;
                    }
                }
            }
        }
        if !args_ok {
            continue;
        }
        let needs_cursor = args.iter().any(ArgTemplate::needs_cursor);
        out.push(UserProgram {
            name,
            program: expanded,
            args,
            mode,
            desc,
            needs_cursor,
        });
    }
    (out, warnings)
}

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

/// Kind of an entry listed in the companion tools window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    User(UserProgram),
    Builtin(&'static ToolSpec),
}

/// Probed installation status of one companion window item (user-registered or built-in).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionItem {
    pub kind: ItemKind,
    /// 0-based index among items sharing the same name (keeps cursor stable
    /// when duplicate names exist).
    pub occurrence: usize,
    /// Full path to the executable if found.
    pub found: Option<PathBuf>,
    /// Matched executable name (e.g. `"fdfind"` on Debian/Ubuntu).
    pub found_name: Option<String>,
}

impl CompanionItem {
    /// Stable identifier used to preserve cursor position across reloads,
    /// distinguishing duplicate names by their occurrence index.
    pub fn key(&self) -> (String, usize) {
        match &self.kind {
            ItemKind::User(u) => (format!("user:{}", u.name), self.occurrence),
            ItemKind::Builtin(b) => (format!("builtin:{}", b.id), self.occurrence),
        }
    }

    pub fn display_name(&self) -> &str {
        match &self.kind {
            ItemKind::User(u) => &u.name,
            ItemKind::Builtin(b) => b.display_name,
        }
    }

    pub fn description(&self) -> &str {
        match &self.kind {
            ItemKind::User(u) => &u.desc,
            ItemKind::Builtin(b) => b.description(),
        }
    }
}

/// Probed installation status of one built-in companion tool.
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

/// Probe user-registered `[[programs]]` (listed first) and the 5 built-in
/// companion tools, plus detect the primary system package manager (skipping
/// `npm`). Worker thread only.
pub fn probe_all_with_user(
    runner: &dyn Runner,
    user_programs: &[UserProgram],
    cancel: &AtomicBool,
) -> (Vec<CompanionItem>, Option<Manager>) {
    let (builtin, manager) = probe_all(runner, cancel);
    let mut items = Vec::with_capacity(user_programs.len() + builtin.len());
    let mut seen_names: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for prog in user_programs {
        let occ = {
            let entry = seen_names.entry(prog.name.as_str()).or_insert(0);
            let cur = *entry;
            *entry += 1;
            cur
        };
        let found = runner.find_program_path(&prog.program);
        let found_name = found
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(String::from);
        items.push(CompanionItem {
            kind: ItemKind::User(prog.clone()),
            occurrence: occ,
            found,
            found_name,
        });
    }
    for st in builtin {
        items.push(CompanionItem {
            kind: ItemKind::Builtin(st.spec),
            occurrence: 0,
            found: st.found,
            found_name: st.found_name.map(String::from),
        });
    }
    (items, manager)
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
        _ => false,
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

    #[test]
    fn resolve_programs_validates_paths_modes_placeholders_and_limit() {
        let dir = tempfile::tempdir().unwrap();
        let abs_viewer = dir.path().join("viewer");
        let abs_viewer_toml = toml::Value::String(abs_viewer.to_string_lossy().into_owned());
        let raw_text = format!(
            r#"
            [[programs]]
            name = "Neovim"
            program = "nvim"
            args = ["--", "{{file}}", "{{dir}}", "{{name}}", "{{{{lit}}}}"]
            desc = "Edit\u202E current file"

            [[programs]]
            program = {abs_viewer_toml}
            background = true

            [[programs]]
            name = "\u0007\u202E"
            program = "~/bin/mytool"
            wait = true
            background = true
            extra_unknown = 1

            [[programs]]
            name = "BadRel"
            program = "./local-bin"

            [[programs]]
            name = "BadPlaceholder"
            program = "nvim"
            args = ["{{unknown}}"]

            [[programs]]
            name = "BadBrace"
            program = "nvim"
            args = ["{{dir"]
            "#
        );
        let raw: toml::Value = toml::from_str(&raw_text).unwrap();

        let (progs, warnings) = resolve_programs(raw.get("programs"));
        assert_eq!(progs.len(), 3, "only 3 valid entries: {progs:?}");
        assert_eq!(progs[0].name, "Neovim");
        assert_eq!(progs[0].desc, "Edit current file");
        assert_eq!(progs[0].mode, RunMode::Foreground);
        assert!(progs[0].needs_cursor);
        assert_eq!(progs[1].name, "viewer");
        assert_eq!(progs[1].mode, RunMode::Background);
        assert!(!progs[1].needs_cursor);
        // Control-only + BiDi-only name falls back to program file name
        assert_eq!(progs[2].name, "mytool");
        assert_eq!(progs[2].mode, RunMode::Wait);

        // Specific warning assertions per invalid item
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("programs[3]") && w.contains("extra_unknown")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("programs[3]") && w.contains("name")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("programs[3]")
                && w.contains("wait")
                && w.contains("background")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("programs[4]") && w.contains("program")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("programs[5]") && w.contains("unknown")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("programs[6]") && w.contains("{dir")),
            "{warnings:?}"
        );

        // Limit of 50 entries
        let many: Vec<toml::Value> = (0..55)
            .map(|i| {
                let mut t = toml::map::Map::new();
                t.insert("name".into(), toml::Value::String(format!("p{i}")));
                t.insert("program".into(), toml::Value::String("echo".into()));
                toml::Value::Table(t)
            })
            .collect();
        let (capped, cap_warn) = resolve_programs(Some(&toml::Value::Array(many)));
        assert_eq!(capped.len(), MAX_USER_PROGRAMS);
        assert!(cap_warn.iter().any(|w| w.contains("50")), "{cap_warn:?}");

        // End-to-end config.toml -> Settings.programs
        let cfg_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            cfg_dir.path().join("config.toml"),
            r#"
[[programs]]
name = "MyEditor"
program = "nvim"
args = ["{file}"]
"#,
        )
        .unwrap();
        let settings = crate::config::load_settings(Some(cfg_dir.path()));
        assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
        assert_eq!(settings.programs.len(), 1);
        assert_eq!(settings.programs[0].name, "MyEditor");
    }

    #[cfg(windows)]
    #[test]
    fn check_windows_path_rejects_verbatim_and_trailing_dot_or_space() {
        let verbatim = Path::new(r"\\?\C:\tools\app.exe");
        let trailing_dot = Path::new(r"C:\tools\foo.");
        let trailing_space = Path::new(r"C:\tools\bar ");

        // program rejection in resolve_programs
        for bad in [verbatim, trailing_dot, trailing_space] {
            let mut t = toml::map::Map::new();
            t.insert("name".into(), toml::Value::String("Bad".into()));
            t.insert(
                "program".into(),
                toml::Value::String(bad.to_string_lossy().into_owned()),
            );
            let (progs, warnings) =
                resolve_programs(Some(&toml::Value::Array(vec![toml::Value::Table(t)])));
            assert!(progs.is_empty(), "must reject {bad:?}");
            assert!(!warnings.is_empty(), "must warn for {bad:?}");
        }

        // {dir} and {file} rejection in expand_args
        let dir_tmpl = vec![parse_arg_template("{dir}").unwrap()];
        let file_tmpl = vec![parse_arg_template("{file}").unwrap()];
        let ok_dir = Path::new(r"C:\tools");
        for bad in [verbatim, trailing_dot, trailing_space] {
            assert!(expand_args(&dir_tmpl, bad, None).is_err(), "{bad:?}");
            assert!(
                expand_args(&file_tmpl, ok_dir, Some(bad)).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn expand_args_is_single_pass_preserves_odd_names_and_guards_leading_dash() {
        let templates = vec![
            parse_arg_template("{dir}").unwrap(),
            parse_arg_template("{file}").unwrap(),
            parse_arg_template("{name}").unwrap(),
            parse_arg_template("{{literal}}").unwrap(),
        ];
        let dir = tempfile::tempdir().unwrap();
        let weird = dir.path().join("{dir} 'q'\n.txt");
        let expanded = expand_args(&templates, dir.path(), Some(&weird)).unwrap();
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded[0], dir.path().as_os_str());
        assert_eq!(expanded[1], weird.as_os_str());
        // `{name}` is stem without `.txt`, and `{dir}` inside it MUST NOT be re-expanded!
        assert_eq!(expanded[2], OsString::from("{dir} 'q'\n"));
        assert_eq!(expanded[3], OsString::from("{literal}"));

        // Leading `-` from `{name}` must be refused (option injection guard)
        let dash_file = dir.path().join("-rf.txt");
        let name_only = vec![parse_arg_template("{name}").unwrap()];
        let err = expand_args(&name_only, dir.path(), Some(&dash_file)).unwrap_err();
        assert!(err.contains("'-'"), "{err}");

        // `{file}` is an absolute path so `-rf.txt` inside a dir is fine
        let file_only = vec![parse_arg_template("{file}").unwrap()];
        assert!(expand_args(&file_only, dir.path(), Some(&dash_file)).is_ok());

        // Missing cursor refuses `{file}` / `{name}`
        assert!(expand_args(&file_only, dir.path(), None).is_err());

        // Non-UTF-8 filename on Unix stays intact as one OsString
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = std::ffi::OsStr::from_bytes(b"bad\xff.txt");
            let non_utf8 = dir.path().join(raw);
            let out = expand_args(&file_only, dir.path(), Some(&non_utf8)).unwrap();
            assert_eq!(out[0], non_utf8.as_os_str());
        }
    }
}
