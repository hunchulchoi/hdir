//! Managed command aliases (`aliases.toml`) plus generated shell scripts
//! (`aliases.sh`, `aliases.fish`, `aliases.ps1`) sourced by `shell/hdir.*`.
//!
//! `hdir` never touches the user's `~/.zshrc`, `~/.bashrc`, `config.fish` or
//! PowerShell `$PROFILE` directly: it writes only inside its own config
//! directory, and the existing `shell/hdir.*` wrapper sources the generated
//! file on startup and again right after `hdir` exits.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One managed command alias.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AliasEntry {
    pub name: String,
    pub cmd: String,
}

/// Ordered collection of managed aliases (unique by `name`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AliasStore {
    entries: Vec<AliasEntry>,
}

/// Outcome of reading `aliases.toml` from disk.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub store: AliasStore,
    pub warnings: Vec<String>,
    /// True when an existing `aliases.toml` could not be read or parsed; the
    /// next save keeps a `.bak` copy before replacing it.
    pub broken: bool,
    /// The text of `aliases.toml` as read; `None` when there is no such file
    /// (or it could not be read).
    pub raw: Option<String>,
}

/// One value an alias template can take from the panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Slot {
    /// Nothing to put there (no file under the cursor, no other folder).
    #[default]
    Missing,
    /// The real name is not valid Unicode, so it cannot be written into a
    /// command line text without changing it.
    NotUnicode,
    Text(String),
}

impl Slot {
    /// A real (OS) name: a name that is not valid Unicode is not turned into
    /// a look-alike.
    pub fn from_os(s: &std::ffi::OsStr) -> Slot {
        match s.to_str() {
            Some(t) => Slot::Text(t.to_string()),
            None => Slot::NotUnicode,
        }
    }
}

/// How values are quoted: by the shell that will run the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Quote {
    /// sh, bash, zsh (also a remote panel).
    #[default]
    Sh,
    /// fish: a backslash means something inside single quotes.
    Fish,
    PowerShell,
    /// A shell with no safe quoting (cmd.exe): a placeholder is refused.
    Unsupported,
}

/// Active panel context used to expand `hdir`-only placeholders (`{file}`,
/// `{sel}`, `{dir}`, `{other}`, `{name}`) when running an alias from inside
/// `hdir`.
#[derive(Debug, Clone, Default)]
pub struct ExpandContext {
    pub file: Slot,
    pub selected: Vec<Slot>,
    pub dir: Slot,
    pub other: Slot,
    /// The file name without its extension.
    pub name: Slot,
    pub quote: Quote,
}

pub fn aliases_file(dir: &Path) -> PathBuf {
    dir.join("aliases.toml")
}

pub fn sh_file(dir: &Path) -> PathBuf {
    dir.join("aliases.sh")
}

pub fn fish_file(dir: &Path) -> PathBuf {
    dir.join("aliases.fish")
}

pub fn ps1_file(dir: &Path) -> PathBuf {
    dir.join("aliases.ps1")
}

const MAX_NAME_LEN: usize = 64;

/// Names that must not be shadowed because they are core shell builtins or
/// `hdir`'s own wrapper / built-in command-line verbs.
const RESERVED_NAMES: &[&str] = &[
    "h", "hdir", "cd", "ssh", "local", "alias", "unalias", "function", "if", "else", "for",
    "while", "exit", "return", "source", "set", "unset", "do", "done", "then", "fi", "elif",
    "case", "esac", "in", "until", "select", "time", "command", "builtin", "eval", "exec", "test",
    "true", "false", "end", "begin", "switch", "and", "or", "not",
];

/// Names the generated shell scripts use for themselves.
const RESERVED_PREFIX: &str = "_hdir_";

/// The placeholders that make an alias run only inside `hdir`. A bare `{}` is
/// not one: `find . -exec rm {} \;` must reach the shell untouched.
pub const PLACEHOLDERS: &[&str] = &["{file}", "{sel}", "{dir}", "{other}", "{name}"];

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AliasesFile {
    alias: Vec<AliasEntry>,
}

pub fn validate_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(crate::i18n::t("별칭 이름이 비어 있음", "Alias name is empty").into());
    }
    if trimmed.len() > MAX_NAME_LEN {
        return Err(crate::i18n::t("별칭 이름이 너무 김", "Alias name is too long").into());
    }
    let mut chars = trimmed.chars();
    let first = chars.next().expect("non-empty");
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(crate::i18n::t(
            "별칭 이름은 영문/밑줄로 시작하고 영문·숫자·_·-만 가능",
            "Alias name must start with a letter or _ and use only letters, digits, _ or -",
        )
        .into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if RESERVED_NAMES.contains(&lower.as_str()) || lower.starts_with(RESERVED_PREFIX) {
        return Err(crate::tr!(
            "예약된 이름은 별칭으로 쓸 수 없음: {trimmed}",
            "Reserved name cannot be used as an alias: {trimmed}"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_cmd(cmd: &str) -> Result<String, String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err(crate::i18n::t("명령이 비어 있음", "Command is empty").into());
    }
    if trimmed.contains(['\0', '\r', '\n']) {
        return Err(crate::i18n::t(
            "별칭 명령은 한 줄만 가능 (줄바꿈/NUL 불가)",
            "Alias command must be a single line (no newlines or NUL)",
        )
        .into());
    }
    Ok(trimmed.to_string())
}

/// True when `cmd` uses `hdir` panel placeholders and therefore runs only
/// inside `hdir` rather than being exported to the user's shell profile.
pub fn is_hdir_only(cmd: &str) -> bool {
    PLACEHOLDERS.iter().any(|p| cmd.contains(p))
}

impl AliasStore {
    pub fn entries(&self) -> &[AliasEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&AliasEntry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// Index of an alias whose name is `name` apart from letter case (a
    /// PowerShell function name ignores case), skipping row `except`.
    fn clash(&self, name: &str, except: Option<usize>) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .position(|(i, e)| Some(i) != except && e.name.eq_ignore_ascii_case(name))
    }

    fn clash_error(&self, at: usize) -> String {
        let used = &self.entries[at].name;
        crate::tr!(
            "이미 있는 별칭 이름 (대소문자 무시): {used}",
            "Alias name already used (case is ignored): {used}"
        )
    }

    /// Add a new alias at the end; a name already used is refused, never
    /// replaced. Returns its index.
    pub fn add(&mut self, name: &str, cmd: &str) -> Result<usize, String> {
        let name = validate_name(name)?;
        let cmd = validate_cmd(cmd)?;
        if let Some(at) = self.clash(&name, None) {
            return Err(self.clash_error(at));
        }
        self.entries.push(AliasEntry { name, cmd });
        Ok(self.entries.len() - 1)
    }

    /// Change the alias on row `idx` (name and command); it stays in its
    /// place. A name another alias uses is refused.
    pub fn edit(&mut self, idx: usize, name: &str, cmd: &str) -> Result<(), String> {
        if idx >= self.entries.len() {
            return Err(crate::i18n::t("별칭이 없음", "No such alias").into());
        }
        let name = validate_name(name)?;
        let cmd = validate_cmd(cmd)?;
        if let Some(at) = self.clash(&name, Some(idx)) {
            return Err(self.clash_error(at));
        }
        self.entries[idx] = AliasEntry { name, cmd };
        Ok(())
    }

    /// Set the command of the alias named exactly `name`, or add it. A name
    /// that differs only by case from another alias is refused.
    /// Returns `(index, updated_existing)`.
    pub fn upsert(&mut self, name: &str, cmd: &str) -> Result<(usize, bool), String> {
        let name = validate_name(name)?;
        if let Some(i) = self.entries.iter().position(|e| e.name == name) {
            self.edit(i, &name, cmd)?;
            return Ok((i, true));
        }
        self.add(&name, cmd).map(|i| (i, false))
    }

    pub fn remove(&mut self, idx: usize) -> Option<AliasEntry> {
        if idx < self.entries.len() {
            Some(self.entries.remove(idx))
        } else {
            None
        }
    }

    pub fn move_by(&mut self, idx: usize, delta: isize) -> Option<usize> {
        if idx >= self.entries.len() {
            return None;
        }
        let to = idx.checked_add_signed(delta)?;
        if to >= self.entries.len() || to == idx {
            return None;
        }
        self.entries.swap(idx, to);
        Some(to)
    }
}

pub fn parse_aliases_checked(text: &str) -> Loaded {
    let parsed: AliasesFile = match toml::from_str(text) {
        Ok(f) => f,
        Err(e) => {
            return Loaded {
                store: AliasStore::default(),
                warnings: vec![crate::tr!(
                    "aliases.toml 파싱 실패: {e}",
                    "aliases.toml could not be parsed: {e}"
                )],
                broken: true,
                raw: None,
            };
        }
    };
    let mut store = AliasStore::default();
    let mut warnings = Vec::new();
    for entry in parsed.alias {
        if let Err(why) = store.add(&entry.name, &entry.cmd) {
            warnings.push(format!("aliases.toml ({:?}): {why}", entry.name));
        }
    }
    // An entry that was skipped is lost at the next save: keep the file aside
    let broken = !warnings.is_empty();
    Loaded {
        store,
        warnings,
        broken,
        raw: None,
    }
}

pub fn load_aliases_checked(dir: Option<&Path>) -> Loaded {
    let Some(dir) = dir else {
        return Loaded::default();
    };
    match std::fs::read_to_string(aliases_file(dir)) {
        Ok(t) => {
            let mut loaded = parse_aliases_checked(&t);
            loaded.raw = Some(t);
            loaded
        }
        Err(e) if crate::config::no_file(&aliases_file(dir), &e) => Loaded::default(),
        Err(e) => Loaded {
            store: AliasStore::default(),
            warnings: vec![crate::tr!(
                "aliases.toml 읽기 실패: {e}",
                "aliases.toml could not be read: {e}"
            )],
            broken: true,
            raw: None,
        },
    }
}

pub fn aliases_toml(store: &AliasStore) -> String {
    let mut out = String::new();
    for entry in &store.entries {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[[alias]]\n");
        let name = toml::Value::String(entry.name.clone());
        let cmd = toml::Value::String(entry.cmd.clone());
        out.push_str(&format!("name = {name}\ncmd = {cmd}\n"));
    }
    out
}

fn sh_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

fn fish_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            _ => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// A PowerShell single-quoted string. Besides `'`, PowerShell reads the curly
/// quotes U+2018 to U+201B as quote characters: each is doubled.
fn ps_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

fn exported_entries(store: &AliasStore) -> impl Iterator<Item = &AliasEntry> {
    store.entries.iter().filter(|e| !is_hdir_only(&e.cmd))
}

/// Generate a POSIX/bash/zsh script sourced by `shell/hdir.bash` and `shell/hdir.zsh`.
pub fn render_sh(store: &AliasStore) -> String {
    let mut out = String::from("# Generated by hdir from aliases.toml — do not edit by hand.\n");
    out.push_str("if command -v _hdir_clear_aliases >/dev/null 2>&1; then\n");
    out.push_str("  _hdir_clear_aliases\n");
    out.push_str("fi\n");
    out.push_str("_hdir_clear_aliases() {\n");
    let mut any = false;
    for e in exported_entries(store) {
        any = true;
        out.push_str(&format!("  unalias '{}' 2>/dev/null || true\n", e.name));
    }
    if !any {
        out.push_str("  :\n");
    }
    out.push_str("}\n");
    for e in exported_entries(store) {
        out.push_str(&format!("alias {}={}\n", e.name, sh_single_quote(&e.cmd)));
    }
    out
}

/// Generate a fish script sourced by `shell/hdir.fish`.
pub fn render_fish(store: &AliasStore) -> String {
    let mut out = String::from("# Generated by hdir from aliases.toml — do not edit by hand.\n");
    out.push_str("if functions -q _hdir_clear_aliases\n");
    out.push_str("    _hdir_clear_aliases\n");
    out.push_str("end\n");
    out.push_str("function _hdir_clear_aliases\n");
    for e in exported_entries(store) {
        out.push_str(&format!("    functions -e '{}'\n", e.name));
    }
    out.push_str("end\n");
    for e in exported_entries(store) {
        out.push_str(&format!("alias {} {}\n", e.name, fish_single_quote(&e.cmd)));
    }
    out
}

/// Whether `cmd` is one plain command: the pipe input of the alias can be
/// handed to it. With `;`, `|`, `&` or a line break the input has no single
/// place to go, so the alias then ignores it.
fn ps_single_command(cmd: &str) -> bool {
    !cmd.contains([';', '|', '&', '\n', '\r', '{', '}', '#'])
}

/// The text of the function body of alias `name` in PowerShell: the command
/// and the arguments the caller gave. The second text is the same with the
/// pipe input handed on when there is one (`None` for several parts).
/// An alias named like its own first word (`git` = `git --no-pager`, `ls` =
/// `ls -Force`) would call itself for ever: it calls the command that name
/// meant before (`_hdir_real`).
fn ps_body(name: &str, cmd: &str) -> (String, Option<String>) {
    let first = cmd.split_whitespace().next().unwrap_or_default();
    let call = if first.eq_ignore_ascii_case(name) {
        let rest = &cmd[first.len()..];
        format!("& (_hdir_real {}){rest}", ps_single_quote(first))
    } else {
        cmd.to_string()
    };
    let piped = ps_single_command(cmd).then(|| {
        format!(
            "if ($MyInvocation.ExpectingInput) {{ $input | {call} @args }} else {{ {call} @args }}"
        )
    });
    (format!("{call} @args"), piped)
}

/// Generate a PowerShell script (with UTF-8 BOM for Windows PowerShell 5.1)
/// sourced by `shell/hdir.ps1`. Each alias is made apart, in `try`/`catch`,
/// from the text of its command: one with a syntax error (or a `#` that
/// would hide the arguments) is skipped with a warning naming it, and the
/// others still load. The command is the function `_hdir_a_<name>` and
/// `<name>` a global alias to it: an alias outranks the built-in aliases
/// (`ls`, `cat`) and functions of that name. Reloading inside `function h`
/// updates the caller's interactive session; removing an alias brings back
/// the alias it had replaced.
pub fn render_ps1(store: &AliasStore) -> String {
    let skipped = ps_single_quote(crate::i18n::t(
        "hdir: 별칭을 만들지 못해 건너뜀: ",
        "hdir: alias skipped: ",
    ));
    let lost = ps_single_quote(crate::i18n::t(
        "명령 끝의 # 때문에 인자가 무시됨",
        "a # in the command would hide the arguments",
    ));
    let mut lines: Vec<String> = vec![
        "\u{feff}# Generated by hdir from aliases.toml — do not edit by hand.".into(),
        "if (Test-Path Function:_hdir_clear_aliases) {".into(),
        "    _hdir_clear_aliases".into(),
        "}".into(),
        "if (-not (Test-Path Variable:global:_hdir_orig)) { $global:_hdir_orig = @{} }".into(),
        "function global:_hdir_undo_alias {".into(),
        "    param([string]$Name)".into(),
        "    $a = Get-Alias -Name $Name -Scope Global -ErrorAction SilentlyContinue".into(),
        "    if ($a -and $a.Definition -like '_hdir_a_*') { Remove-Item -LiteralPath \"Alias:$Name\" -Force -ErrorAction SilentlyContinue }".into(),
        "    Remove-Item -LiteralPath \"Function:\\_hdir_a_$Name\" -Force -ErrorAction SilentlyContinue".into(),
        "    if ($global:_hdir_orig.ContainsKey($Name)) {".into(),
        "        $o = $global:_hdir_orig[$Name]; $global:_hdir_orig.Remove($Name)".into(),
        "        Set-Alias -Name $Name -Value $o.Def -Option $o.Opt -Scope Global -Force -ErrorAction SilentlyContinue".into(),
        "    }".into(),
        "}".into(),
        "function global:_hdir_real {".into(),
        "    param([string]$Name)".into(),
        "    $c = $null".into(),
        "    if ($global:_hdir_orig.ContainsKey($Name)) { $c = Get-Command -Name $global:_hdir_orig[$Name].Def -ErrorAction SilentlyContinue | Select-Object -First 1 }".into(),
        "    if (-not $c) { $c = Get-Command -Name $Name -CommandType Function,Cmdlet,ExternalScript,Application -ErrorAction SilentlyContinue | Select-Object -First 1 }".into(),
        "    if (-not $c) { throw \"${Name}: command not found\" }".into(),
        "    $c".into(),
        "}".into(),
        "function global:_hdir_clear_aliases {".into(),
    ];
    for e in exported_entries(store) {
        lines.push(format!("    _hdir_undo_alias {}", ps_single_quote(&e.name)));
    }
    lines.push("}".into());
    lines.push("function global:_hdir_def_alias {".into());
    lines.push("    param([string]$Name, [string]$Body, [string]$Piped)".into());
    lines.push("    try {".into());
    lines.push("        $sb = [scriptblock]::Create($Body)".into());
    lines.push("        $splat = $sb.Ast.Find({ param($n) $n -is [System.Management.Automation.Language.VariableExpressionAst] -and $n.Splatted -and $n.VariablePath.UserPath -eq 'args' }, $true)".into());
    lines.push(format!("        if (-not $splat) {{ throw {lost} }}"));
    // the text of the command is checked alone; the wrapper that hands on
    // the pipe input is only made from a command that parsed
    lines.push(
        "        if ($Piped) { try { $sb = [scriptblock]::Create($Piped) } catch { } }".into(),
    );
    lines.push(
        "        $a = Get-Alias -Name $Name -Scope Global -ErrorAction SilentlyContinue".into(),
    );
    // an alias with AllScope cannot be replaced by one without it; one
    // without it is the only kind a function can remove again
    lines.push("        $opt = 'None'".into());
    lines.push("        if ($a -and $a.Definition -notlike '_hdir_a_*') {".into());
    lines.push(
        "            $global:_hdir_orig[$Name] = @{ Def = $a.Definition; Opt = $a.Options }".into(),
    );
    lines.push("            if ($a.Options -band [System.Management.Automation.ScopedItemOptions]::AllScope) { $opt = 'AllScope' }".into());
    lines.push("        }".into());
    lines.push("        Set-Item -Path \"Function:\\global:_hdir_a_$Name\" -Value $sb".into());
    lines.push(
        "        Set-Alias -Name $Name -Value \"_hdir_a_$Name\" -Option $opt -Scope Global -Force"
            .into(),
    );
    lines.push("    } catch {".into());
    lines.push(format!(
        "        Write-Warning ({skipped} + \"'$Name': \" + $_.Exception.Message)"
    ));
    lines.push("    }".into());
    lines.push("}".into());
    for e in exported_entries(store) {
        let (plain, piped) = ps_body(&e.name, &e.cmd);
        let mut call = format!(
            "_hdir_def_alias {} {}",
            ps_single_quote(&e.name),
            ps_single_quote(&plain)
        );
        if let Some(p) = piped {
            call.push(' ');
            call.push_str(&ps_single_quote(&p));
        }
        lines.push(call);
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

/// Why [`keep_before_save`] copied `aliases.toml` aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The file could not be read or had entries that were skipped.
    Broken(String),
    /// Another hdir window changed it since this one loaded or wrote it.
    Changed(String),
}

/// Before a save replaces `aliases.toml`: keep a numbered copy
/// (`aliases.toml.bak`, `.bak.1`, ...) when `broken`, or when the file is not
/// what this process last loaded or wrote (`known`, `None` for no file): what
/// another window wrote is then not lost silently. `Err` when the copy could
/// not be made: the save must not go on.
pub fn keep_before_save(
    dir: &Path,
    known: Option<&str>,
    broken: bool,
) -> Result<Option<Kept>, String> {
    let current = match std::fs::read_to_string(aliases_file(dir)) {
        Ok(t) => Some(t),
        Err(e) if crate::config::no_file(&aliases_file(dir), &e) => None,
        // unreadable (or not text): keep what is there before replacing it
        Err(_) => {
            return crate::places::backup_named(dir, "aliases.toml")
                .map(|to| Some(Kept::Broken(file_label(&to))));
        }
    };
    let Some(current) = current else {
        return Ok(None);
    };
    if broken {
        return crate::places::backup_named(dir, "aliases.toml")
            .map(|to| Some(Kept::Broken(file_label(&to))));
    }
    if known != Some(current.as_str()) {
        return crate::places::backup_named(dir, "aliases.toml")
            .map(|to| Some(Kept::Changed(file_label(&to))));
    }
    Ok(None)
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Persist `aliases.toml` and regenerate all three shell helper scripts
/// (`aliases.sh`, `aliases.fish`, `aliases.ps1`) atomically. A symlinked
/// file is written through, the link stays.
pub fn save_and_export(dir: &Path, store: &AliasStore) -> Result<(), String> {
    crate::config::make_dir(dir)?;
    crate::config::write_through(&aliases_file(dir), &aliases_toml(store))?;
    write_shell_files(dir, store, false).map(|_| ())
}

/// Write the three shell scripts; with `only_stale`, just those that differ
/// from what `store` gives. Returns how many were written.
fn write_shell_files(dir: &Path, store: &AliasStore, only_stale: bool) -> Result<usize, String> {
    let mut written = 0;
    for (path, text) in [
        (sh_file(dir), render_sh(store)),
        (fish_file(dir), render_fish(store)),
        (ps1_file(dir), render_ps1(store)),
    ] {
        if only_stale && std::fs::read(&path).is_ok_and(|have| have == text.as_bytes()) {
            continue;
        }
        crate::config::write_through(&path, &text)?;
        written += 1;
    }
    Ok(written)
}

/// At start: bring the shell scripts in line with `aliases.toml` (a script
/// from an older hdir, or one that was deleted). Only when the file exists
/// and was read without problems.
pub fn regenerate_shell_files(dir: &Path, store: &AliasStore) -> Result<usize, String> {
    write_shell_files(dir, store, true)
}

/// [`regenerate_shell_files`] from what `aliases.toml` says now (read again
/// just before writing, so a save by another window is not undone). Nothing
/// is written unless the file exists and loads without a problem.
pub fn regenerate_from_disk(dir: &Path) -> Result<usize, String> {
    let fresh = load_aliases_checked(Some(dir));
    if fresh.raw.is_none() || fresh.broken || !fresh.warnings.is_empty() {
        return Ok(0);
    }
    regenerate_shell_files(dir, &fresh.store)
}

/// Attempts to write the aliases and the pause after attempt `n` (0-based):
/// the sum of all pauses is far below [`SAVE_WAIT`].
pub const SAVE_ATTEMPTS: u32 = 6;

pub fn retry_pause(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_millis(20 << attempt.min(4))
}

/// How long the program waits at its end for a save still in flight: longer
/// than all the retries of the worker.
pub const SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// `value` for the command line of `quote`. A value that starts with `-`
/// gets `./` in front so a command cannot read it as an option.
/// Would a program read this file name as something else when it starts a
/// word: an option (`-x`), an editor command (`+!cmd`), or `host:file` (tar)
/// and `scheme:rest`?
fn needs_dot_slash(value: &str) -> bool {
    value.starts_with(['-', '+']) || has_host(value)
}

/// A `:` before any folder, as in `host:file`.
fn has_host(value: &str) -> bool {
    value.split('/').next().is_some_and(|p| p.contains(':'))
}

/// Does this placeholder stand for something of the other panel? One that
/// does is asked about while that panel is not on screen.
fn is_other_panel(placeholder: &str) -> bool {
    matches!(placeholder, "{other}")
}

/// Does the alias text `template` use what the other panel shows?
pub fn names_other_panel(template: &str) -> bool {
    PLACEHOLDERS
        .iter()
        .any(|p| is_other_panel(p) && template.contains(p))
}

/// Is this placeholder a whole path, which needs no `./`? (`C:\\` is a drive.)
fn is_folder(placeholder: &str) -> bool {
    matches!(placeholder, "{dir}" | "{other}")
}

/// `lead`: the value starts a word (or follows a `=`).
fn quote_arg(value: &str, quote: Quote, lead: bool) -> Result<String, String> {
    let safe = if lead && needs_dot_slash(value) {
        format!("./{value}")
    } else {
        value.to_string()
    };
    match quote {
        Quote::Sh => Ok(sh_single_quote(&safe)),
        Quote::Fish => Ok(fish_single_quote(&safe)),
        Quote::PowerShell => Ok(ps_single_quote(&safe)),
        Quote::Unsupported => Err(crate::i18n::t(
            "이 셸(cmd.exe)에서는 {file} 같은 자리표시자를 쓸 수 없음 (PowerShell이나 sh 필요)",
            "Placeholders such as {file} cannot be used with this shell (cmd.exe); use PowerShell or sh",
        )
        .into()),
    }
}

/// How values are quoted for a command line that runs on a server
/// (`remote`, always sh: the local shell does not matter) or in `shell` here.
pub fn quote_for(remote: bool, shell: crate::cmdline::ShellKind) -> Quote {
    use crate::cmdline::ShellKind;
    if remote {
        return Quote::Sh;
    }
    match shell {
        ShellKind::Posix => Quote::Sh,
        ShellKind::Fish => Quote::Fish,
        ShellKind::PowerShell => Quote::PowerShell,
        ShellKind::Cmd => Quote::Unsupported,
    }
}

fn slot_text<'a>(slot: &'a Slot, what: &str) -> Result<&'a str, String> {
    match slot {
        Slot::Text(t) => Ok(t),
        Slot::Missing => Err(match what {
            "{file}" | "{name}" | "{sel}" => crate::tr!(
                "{what}: 커서가 가리키는 파일이 없어 실행하지 않음",
                "{what}: no file under the cursor, so nothing was run"
            ),
            "{dir}" => crate::tr!(
                "{what}: 이 패널은 디스크의 폴더가 아니어서 (압축 파일 안) 실행하지 않음",
                "{what}: this panel is not a folder on disk (inside an archive), so nothing was run"
            ),
            _ => crate::tr!(
                "{what}: 반대편 패널이 이 패널과 같은 종류의 폴더가 아니어서 실행하지 않음",
                "{what}: the other panel is not a folder of the same kind, so nothing was run"
            ),
        }),
        Slot::NotUnicode => Err(crate::tr!(
            "{what}: 이름이 유니코드가 아니어서 실행하지 않음",
            "{what}: the name is not valid Unicode, so nothing was run"
        )),
    }
}

/// The text of one placeholder other than `{sel}`.
fn single_value<'a>(ctx: &'a ExpandContext, p: &str) -> Result<&'a str, String> {
    let slot = match p {
        "{file}" => &ctx.file,
        "{dir}" => &ctx.dir,
        "{other}" => &ctx.other,
        _ => &ctx.name,
    };
    slot_text(slot, p)
}

/// The values `{sel}` stands for: the selection, else the cursor file.
fn sel_values(ctx: &ExpandContext) -> Result<Vec<&str>, String> {
    let items: &[Slot] = if ctx.selected.is_empty() {
        std::slice::from_ref(&ctx.file)
    } else {
        &ctx.selected
    };
    items.iter().map(|i| slot_text(i, "{sel}")).collect()
}

/// Split `word` into literal text and the placeholders in it.
fn word_parts(word: &str) -> Vec<(bool, &str)> {
    let mut parts = Vec::new();
    let mut lit_from = 0;
    let mut i = 0;
    'scan: while i < word.len() {
        for p in PLACEHOLDERS {
            if word[i..].starts_with(p) {
                if lit_from < i {
                    parts.push((false, &word[lit_from..i]));
                }
                parts.push((true, &word[i..i + p.len()]));
                i += p.len();
                lit_from = i;
                continue 'scan;
            }
        }
        i += word[i..].chars().next().map_or(1, char::len_utf8);
    }
    if lit_from < word.len() {
        parts.push((false, &word[lit_from..]));
    }
    parts
}

/// Characters a literal may have where it touches a placeholder: nothing a
/// shell reads as syntax. PowerShell also takes `\` (a path separator there)
/// but not `,` (it would make an array).
fn plain_literal(s: &str, quote: Quote) -> bool {
    s.chars().all(|c| {
        c.is_alphanumeric()
            || matches!(c, '.' | '_' | '/' | ':' | '=' | '@' | '%' | '+' | '-')
            || (c == ',' && quote != Quote::PowerShell)
            || (c == '\\' && quote == Quote::PowerShell)
    })
}

fn has_ps_wildcard(s: &str) -> bool {
    s.contains(['[', ']', '*', '?'])
}

/// The built-in PowerShell aliases of cmdlets that take file names; on
/// Windows they stand for the cmdlet (on Linux `ls` and `cp` are programs).
const PS_CMDLET_ALIASES: &[&str] = &[
    "cat", "copy", "cp", "cpi", "del", "dir", "erase", "gc", "gci", "ls", "mi", "move", "mv", "rd",
    "ri", "rm", "rmdir", "type",
];

/// A word that names a cmdlet (`Copy-Item`, or a built-in alias of one on
/// Windows) rather than a program: its parameters bind by name and position.
fn ps_cmdlet_like(word: &str) -> bool {
    let w = word
        .trim_start_matches(['(', '$', '&'])
        .to_ascii_lowercase();
    let mut it = w.split('-');
    let verb_noun = match (it.next(), it.next(), it.next()) {
        (Some(a), Some(b), None) => [a, b]
            .iter()
            .all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_alphabetic())),
        _ => false,
    };
    verb_noun || (cfg!(windows) && PS_CMDLET_ALIASES.contains(&w.as_str()))
}

fn refuse_word(word: &str) -> String {
    crate::tr!(
        "자리표시자 옆에 따옴표·기호가 붙은 단어는 쓸 수 없음 ({word}): 파일 이름이 명령으로 읽힐 수 있으니 자리표시자를 영문·숫자·. _ / : = @ % + - 와만 붙이거나 따로 쓸 것",
        "A placeholder cannot touch quotes or symbols ({word}): a file name could be read as code. Keep only letters, digits and . _ / : = @ % + - next to it, or give it a word of its own"
    )
}

fn has_placeholder(text: &str) -> bool {
    PLACEHOLDERS.iter().any(|p| text.contains(p))
}

/// The name of a command word: no folder, no quotes.
fn command_name(word: &str) -> &str {
    let w = word.trim_matches(['\'', '"']);
    w.rsplit(['/', '\\']).next().unwrap_or(w)
}

/// `name` without the ending Windows adds to programs.
fn no_exe(name: &str) -> &str {
    for end in [".exe", ".cmd"] {
        if let Some(cut) = name.len().checked_sub(end.len())
            && name.is_char_boundary(cut)
            && name[cut..].eq_ignore_ascii_case(end)
        {
            return &name[..cut];
        }
    }
    name
}

/// Why a template with placeholders is refused.
fn grammar_error(why: String) -> String {
    crate::tr!(
        "자리표시자를 쓸 수 없는 명령: {why}",
        "Placeholders cannot be used here: {why}"
    )
}

/// Text that starts code, refused anywhere in a template with placeholders
/// (inside a closed sh or fish single-quoted string it is only text).
const CODE_STARTS: &[&str] = &["$(", "${", "$[", "$'", "$\"", "((", "<(", ">(", "<<"];
const PS_CODE_STARTS: &[&str] = &["@(", "@{", "@'", "@\"", "<#", "--%"];
/// PowerShell joins `-'-%'` into `--%`, which turns quoting off for the rest.
fn glued_quote() -> String {
    crate::i18n::t(
        "PowerShell에서는 따옴표로 감싼 글자를 다른 글자에 붙일 수 없음",
        "in PowerShell a quoted text cannot be glued to other text",
    )
    .into()
}

/// The variables a template with placeholders may use. `$PWD`, `$_` and the
/// like hold the folder or the last argument, so a name would come back as
/// text of the template. `rest` is what follows the `$`.
fn check_variable(rest: &str, ps: bool) -> Result<(), String> {
    const SH: &[&str] = &["HOME", "USER", "LOGNAME", "TMPDIR"];
    const PS: &[&str] = &[
        "home",
        "env:home",
        "env:userprofile",
        "env:username",
        "env:temp",
        "env:tmp",
        "env:appdata",
        "env:localappdata",
        "env:onedrive",
    ];
    if rest.is_empty() || rest.starts_with(|c: char| c == '"' || c.is_ascii_whitespace()) {
        return Ok(()); // only a dollar sign
    }
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || (ps && c == ':')))
        .unwrap_or(rest.len());
    let name = &rest[..end];
    let known = if ps {
        PS.contains(&name.to_ascii_lowercase().as_str())
    } else {
        SH.contains(&name)
    };
    // zsh evaluates `$HOME[...]` and `$HOME:h`, PowerShell `$HOME.x`
    let alone = rest[end..]
        .chars()
        .next()
        .is_none_or(|c| c.is_ascii_whitespace() || "\"/\\;|&".contains(c));
    if known && alone {
        return Ok(());
    }
    Err(crate::tr!(
        "변수 ${name} 는 쓸 수 없음",
        "the variable ${name} is not allowed"
    ))
}

/// Split `t` into the words of its simple commands, refusing every construct
/// that is not one (see [`check_grammar`]). Returns each command with its
/// words, and whether a `|` feeds it.
fn split_commands(t: &str, q: Quote) -> Result<Vec<(bool, Vec<String>)>, String> {
    let ps = q == Quote::PowerShell;
    let mut parts: Vec<(bool, Vec<String>)> = vec![(false, Vec::new())];
    let mut word = String::new();
    let mut open: Option<char> = None;
    let mut i = 0;
    let end_word = |parts: &mut Vec<(bool, Vec<String>)>, word: &mut String| {
        if !word.is_empty() {
            parts
                .last_mut()
                .expect("a part")
                .1
                .push(std::mem::take(word));
        }
    };
    while i < t.len() {
        let rest = &t[i..];
        let c = rest.chars().next().expect("not empty");
        if let Some(p) = PLACEHOLDERS.iter().find(|p| rest.starts_with(**p)) {
            if open.is_some() {
                return Err(crate::tr!(
                    "{p}가 따옴표 안에 있음",
                    "{p} is inside quotes (a quote in the name could end it)"
                ));
            }
            word.push_str(p);
            i += p.len();
            continue;
        }
        let mut step = c.len_utf8();
        let plain_text = open == Some('\'') && !ps;
        if !plain_text {
            let bad = CODE_STARTS.iter().find(|b| rest.starts_with(**b)).copied();
            let ps_bad = ps
                .then(|| {
                    PS_CODE_STARTS
                        .iter()
                        .find(|b| rest.starts_with(**b))
                        .copied()
                })
                .flatten();
            if let Some(b) = bad.or(ps_bad) {
                return Err(crate::tr!("{b} 는 쓸 수 없음", "{b} is not allowed"));
            }
            if c == '`' || (ps && ('\u{2018}'..='\u{201E}').contains(&c)) {
                return Err(crate::tr!("{c} 는 쓸 수 없음", "{c} is not allowed"));
            }
        }
        if c == '$' && open != Some('\'') {
            check_variable(&rest[1..], ps)?;
        }
        match open {
            Some(qc) => {
                word.push(c);
                if c == qc {
                    let next = rest[step..].chars().next();
                    if ps && next == Some(qc) {
                        word.push(qc); // `''` is a quote inside the string
                        step += 1;
                    } else if ps
                        && next.is_some_and(|n| !n.is_ascii_whitespace() && !";|&".contains(n))
                    {
                        return Err(glued_quote());
                    } else {
                        open = None;
                    }
                } else if c == '\\'
                    && !ps
                    && (qc == '"' || q == Quote::Fish)
                    && let Some(n) = rest[step..].chars().next()
                {
                    word.push(n);
                    step += n.len_utf8();
                }
            }
            None => match c {
                '\\' if !ps => {
                    word.push(c);
                    if let Some(n) = rest[step..].chars().next() {
                        word.push(n);
                        step += n.len_utf8();
                    }
                }
                '\'' | '"' if ps && !word.is_empty() && !word.ends_with('=') => {
                    return Err(glued_quote());
                }
                '\'' | '"' => {
                    open = Some(c);
                    word.push(c);
                }
                c if c.is_ascii_whitespace() && !matches!(c, '\n' | '\r') => {
                    end_word(&mut parts, &mut word)
                }
                '\n' | '\r' if rest.trim().is_empty() => end_word(&mut parts, &mut word),
                '\n' | '\r' => {
                    return Err(crate::tr!(
                        "줄바꿈은 쓸 수 없음",
                        "a line break is not allowed"
                    ));
                }
                ';' | '|' | '&' => {
                    let next = rest[step..].chars().next();
                    if c == '&' && word.ends_with(['<', '>']) {
                        word.push(c); // 2>&1
                    } else if c == '&'
                        && ps
                        && word.is_empty()
                        && parts.last().is_some_and(|p| p.1.is_empty())
                    {
                        word.push(c); // the call operator
                    } else if c == '&' && next != Some('&') && !ps && rest[step..].trim().is_empty()
                    {
                        end_word(&mut parts, &mut word); // a final &
                    } else if c == '&' && next != Some('&') {
                        return Err(crate::tr!(
                            "& 는 맨 끝에만 쓸 수 있음",
                            "& is only allowed at the very end"
                        ));
                    } else {
                        let double = matches!(c, '|' | '&') && next == Some(c);
                        if double {
                            step += 1;
                        }
                        end_word(&mut parts, &mut word);
                        parts.push((c == '|' && !double, Vec::new()));
                    }
                }
                '(' | ')' | '{' | '}' => {
                    return Err(crate::tr!(
                        "따옴표 밖의 {c} 는 쓸 수 없음",
                        "{c} outside quotes is not allowed"
                    ));
                }
                // a name with a newline (or `#>`) could end the comment
                '#' if ps || word.is_empty() || word.ends_with(['<', '>', '&']) => {
                    return Err(crate::tr!(
                        "주석(#)은 쓸 수 없음",
                        "a comment (#) is not allowed"
                    ));
                }
                '[' if rest.starts_with("[[") => {
                    return Err(crate::tr!(
                        "[[ 는 쓸 수 없음",
                        "[[ is not allowed outside quotes"
                    ));
                }
                _ => word.push(c),
            },
        }
        i += step;
    }
    if open.is_some() {
        return Err(crate::tr!("닫히지 않은 따옴표", "an unclosed quote"));
    }
    end_word(&mut parts, &mut word);
    parts.retain(|p| !p.1.is_empty());
    Ok(parts)
}

/// A command word made of plain characters only, so that the shell runs what
/// is written (`s\h` is `sh` for a Unix shell).
fn plain_command(w: &str, q: Quote) -> bool {
    !w.is_empty()
        && w.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(c, '.' | '_' | '/' | '-' | '+')
                || (q == Quote::PowerShell && matches!(c, '\\' | ':'))
        })
}

fn fully_quoted(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 2
        && matches!(b[0], b'\'' | b'"')
        && b[b.len() - 1] == b[0]
        && !w[1..w.len() - 1].contains(b[0] as char)
}

/// Where the first wildcard the shell would expand is in `w`.
fn bare_glob(w: &str, ps: bool) -> Option<usize> {
    let mut open = None;
    let mut escaped = false;
    for (i, c) in w.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match c {
            '\\' if !ps && open != Some('\'') => escaped = true,
            '\'' | '"' if open.is_none() => open = Some(c),
            c if open == Some(c) => open = None,
            '*' | '?' | '[' if open.is_none() => return Some(i),
            _ => {}
        }
    }
    None
}

/// Could a wildcard word turn into an option? `*` brings in a file called
/// `--checkpoint-action=exec=x`; `./*`, `{dir}/*` and `--include=*` do not.
fn glob_brings_options(w: &str, ps: bool) -> bool {
    bare_glob(w, ps).is_some_and(|i| {
        let lead = &w[..i];
        if lead.starts_with('-') {
            !(lead.starts_with("--") && lead.contains('='))
        } else {
            !lead.contains('/')
        }
    })
}

/// Is this command nothing but `cd {dir}`?
fn is_cd(part: &[String]) -> bool {
    part.len() == 2
        && ["cd", "set-location"].contains(&part[0].to_ascii_lowercase().as_str())
        && (is_folder(&part[1]) || !has_placeholder(&part[1]))
}

/// One simple command of a template with placeholders: it must be on the list
/// of commands that take names as data. `free`: it gets no placeholder and
/// cannot see one, so only its form is checked. Returns the command's name.
fn check_command(part: &[String], q: Quote, piped: bool, free: bool) -> Result<String, String> {
    let ps = q == Quote::PowerShell;
    let mut words: Vec<&str> = Vec::new();
    let mut skip_target = false;
    for w in part {
        if std::mem::take(&mut skip_target) {
            continue;
        }
        let core = w.trim_start_matches(|c: char| c.is_ascii_digit());
        if core.starts_with(['<', '>']) {
            skip_target = core.chars().all(|c| matches!(c, '<' | '>' | '|'));
            continue;
        }
        words.push(w);
    }
    let mut words = words.as_slice();
    let call = ps && words.first() == Some(&"&");
    // `sudo rm {file}`: sudo itself, without options, only hands it on
    if call
        || (!ps
            && words.len() > 1
            && plain_command(words[0], q)
            && command_name(words[0]) == "sudo")
    {
        words = &words[1..];
    }
    let Some((&first, args)) = words.split_first() else {
        return Ok(String::new());
    };
    let name = command_name(first);
    if free {
        return Ok(name.to_string());
    }
    if !(plain_command(first, q) || (call && fully_quoted(first))) {
        return Err(crate::tr!(
            "명령 이름 {first} 가 단순한 글자가 아님",
            "the command word {first} is not plain text"
        ));
    }
    let bare = if ps { no_exe(name) } else { name };
    if !crate::alias_commands::allowed(bare, ps, piped) {
        return Err(if piped {
            crate::tr!(
                "| 뒤의 {name} 은(는) 허용 목록에 없음 (README의 별칭 부분 참고)",
                "{name} after | is not on the list of allowed commands (see the README)"
            )
        } else {
            crate::tr!(
                "{name} 은(는) 허용 목록에 없음 (README의 별칭 부분 참고)",
                "{name} is not on the list of allowed commands (see the README)"
            )
        });
    }
    if let Some(a) = crate::alias_commands::code_argument(bare, args) {
        return Err(crate::tr!(
            "{name} 의 {a} 는 다른 명령을 실행할 수 있음",
            "{a} can make {name} run another command"
        ));
    }
    if !(ps && ps_cmdlet_like(name))
        && let Some(a) = args.iter().find(|a| glob_brings_options(a, ps))
    {
        return Err(crate::tr!(
            "{a} 의 와일드카드가 옵션처럼 생긴 파일 이름을 불러올 수 있음: 앞에 ./ 를 붙이거나 따옴표로 감쌀 것",
            "the wildcard in {a} can bring in a file named like an option: put ./ before it, or quote it"
        ));
    }
    // with its `.exe`: `cp.exe` is a program, `cp` a cmdlet
    Ok(name.to_string())
}

/// A template with placeholders must be simple commands joined by `;` `|`
/// `||` `&&` (and a final `&`), with plain words, whole quoted strings and
/// words made of placeholders, and every command must be on the list of
/// [`crate::alias_commands`]. Anything else is refused. One exception: when
/// the only placeholders are in `cd {dir}`, the commands after it are the
/// user's own (they never see the name).
/// Returns the command name for each word with a placeholder, in order.
fn check_grammar(template: &str, q: Quote) -> Result<Vec<String>, String> {
    let parts = split_commands(template, q).map_err(grammar_error)?;
    let holds = |part: &[String]| part.iter().any(|w| has_placeholder(w));
    let only_cd = parts.iter().all(|(_, p)| !holds(p) || is_cd(p));
    let mut commands = Vec::new();
    let mut fed_by_cd = false;
    for (piped, part) in &parts {
        if !*piped {
            fed_by_cd = holds(part);
        }
        let free = only_cd && !fed_by_cd;
        let name = check_command(part, q, *piped, free).map_err(grammar_error)?;
        let words = part.iter().filter(|w| has_placeholder(w)).count();
        commands.extend(std::iter::repeat_n(name, words));
    }
    Ok(commands)
}

/// tar reads `host:file` as a file on another computer and calls ssh; glued
/// behind other text nothing can be put in front of the name.
fn refuse_tar_host(cmd: Option<&str>, value: &str) -> Result<(), String> {
    if cmd.is_some_and(|c| no_exe(c).eq_ignore_ascii_case("tar")) && has_host(value) {
        return Err(crate::tr!(
            "tar는 이름의 : 을 다른 컴퓨터로 읽음: {value}",
            "tar reads the : in this name as another computer: {value}"
        ));
    }
    Ok(())
}

/// On Windows some programs are batch files: cmd.exe reads their arguments
/// again, so `%USERNAME%` and `^` change, and an older PowerShell passes `x&y`
/// without quotes.
fn refuse_for_batch(cmd: Option<&str>, value: &str) -> Result<(), String> {
    const BATCH: &[&str] = &["code", "cursor", "gvim", "trash", "vi", "view", "vim"];
    let batch = cmd.is_some_and(|c| {
        let c = c.to_ascii_lowercase();
        c.ends_with(".cmd") || BATCH.contains(&c.as_str())
    });
    if batch && value.contains(['&', '|', '^', '%', '<', '>']) {
        return Err(crate::tr!(
            "이름의 & | ^ % 를 cmd.exe가 다르게 읽을 수 있어 실행하지 않음: {value}",
            "cmd.exe could read the & | ^ % in this name as something else, so nothing was run: {value}"
        ));
    }
    Ok(())
}

/// One whitespace-delimited word of the template that holds placeholders,
/// expanded for `ctx.quote`. `prev` is the word before it, `cmd` the first
/// word of its command part.
fn expand_word(
    word: &str,
    prev: Option<&str>,
    cmd: Option<&str>,
    ctx: &ExpandContext,
) -> Result<String, String> {
    let parts = word_parts(word);
    let ps = ctx.quote == Quote::PowerShell;
    if parts.iter().any(|(ph, t)| *ph && *t == "{sel}") {
        // a list of arguments cannot be glued to other text
        if parts.len() != 1 {
            return Err(crate::tr!(
                "{{sel}}는 다른 글자와 붙이지 말고 따로 쓸 것: {word}",
                "{{sel}} must be a word of its own, not joined to other text: {word}"
            ));
        }
        let values = sel_values(ctx)?;
        let mut out = Vec::with_capacity(values.len());
        for v in &values {
            if ps {
                refuse_for_batch(cmd, v)?;
            }
            out.push(quote_value(v, ctx, prev)?);
        }
        let mut sep = " ";
        if ps && values.len() > 1 && cmd.is_some_and(ps_cmdlet_like) {
            // a cmdlet binds its parameters by name and position: several
            // names must be one array, handed to the parameter before
            if prev.is_some_and(|p| p.starts_with('-') && p.len() > 1) {
                sep = ",";
            } else {
                return Err(crate::tr!(
                    "PowerShell cmdlet에는 {{sel}} 앞에 -매개변수 이름이 있어야 함 (예: -LiteralPath {{sel}}): 안 그러면 둘째 파일이 다른 매개변수에 묶임",
                    "For a PowerShell cmdlet, {{sel}} needs a -Parameter before it (such as -LiteralPath {{sel}}), else the second file binds to another parameter"
                ));
            }
        }
        return Ok(out.join(sep));
    }
    if ps && word.starts_with('-') && word.contains(':') {
        return Err(crate::tr!(
            "PowerShell에서 -이름:값 꼴에는 자리표시자를 쓸 수 없음 ({word}): 값을 띄워 따로 쓸 것",
            "In PowerShell a placeholder cannot be used in a -Name:value word ({word}); put the value in a word of its own"
        ));
    }
    if let Some((false, lead)) = parts.first()
        && lead.starts_with(['-', '+'])
    {
        // `vim +{file}` and `zip -TT{file}` would make an option of the name
        let long = lead.starts_with("--") && lead.contains('=');
        let sevenzip = *lead == "-o" && cmd.is_some_and(|c| c.starts_with("7z"));
        if !long && !sevenzip {
            return Err(crate::tr!(
                "옵션에 바로 붙은 자리표시자는 쓸 수 없음 ({word}): 띄어 쓰거나 --이름= 꼴로 쓸 것",
                "A placeholder cannot be glued to an option ({word}); put a space between, or use --name="
            ));
        }
    }
    // the text touching a placeholder may only be plain; a leading `~/` is
    // left for sh and fish to expand
    for (n, (ph, t)) in parts.iter().enumerate() {
        if *ph {
            continue;
        }
        let mut t = *t;
        if n == 0 && !ps && ctx.quote != Quote::Unsupported && t.starts_with("~/") {
            t = &t[2..];
        }
        // `{dir}/*`: the shell or the cmdlet reads the wildcard
        let glob = !ps || cmd.is_some_and(ps_cmdlet_like);
        let plain: String = t
            .chars()
            .filter(|c| !(glob && matches!(c, '*' | '?')))
            .collect();
        if !plain_literal(&plain, ctx.quote) {
            return Err(refuse_word(word));
        }
    }
    if !ps {
        let mut out = String::new();
        let mut before = "";
        for (ph, t) in parts {
            if ph {
                let v = single_value(ctx, t)?;
                let lead = !is_folder(t) && (out.is_empty() || before.ends_with('='));
                if !lead && !is_folder(t) && !before.contains('/') {
                    refuse_tar_host(cmd, v)?;
                }
                out.push_str(&quote_arg(v, ctx.quote, lead)?);
            } else {
                out.push_str(t);
                before = t;
            }
        }
        return Ok(out);
    }
    // PowerShell reads 'a'/'b' as two arguments and 'a'.bak as a method
    // call: the whole word is built from raw text and quoted once.
    let mut joined = String::new();
    for (ph, t) in &parts {
        if *ph {
            let v = single_value(ctx, t)?;
            refuse_for_batch(cmd, v)?;
            check_wildcards(v, prev)?;
            if !joined.is_empty() && !is_folder(t) && !joined.contains(['/', '\\']) {
                refuse_tar_host(cmd, v)?;
            }
            joined.push_str(v);
        } else {
            joined.push_str(t);
        }
    }
    if needs_dot_slash(&joined) && matches!(parts.first(), Some((true, p)) if !is_folder(p)) {
        joined.insert_str(0, "./");
    }
    Ok(ps_single_quote(&joined))
}

fn check_wildcards(value: &str, prev: Option<&str>) -> Result<(), String> {
    if has_ps_wildcard(value) && !prev.is_some_and(|p| p.eq_ignore_ascii_case("-LiteralPath")) {
        return Err(crate::tr!(
            "PowerShell은 {value} 의 [ ] * ? 를 와일드카드로 읽어 다른 파일에 닿을 수 있어 실행하지 않음 (-LiteralPath 를 앞에 쓸 것)",
            "PowerShell would read the [ ] * ? in {value} as wildcards and could touch other files, so nothing was run (put -LiteralPath before it)"
        ));
    }
    Ok(())
}

/// A whole value as one argument (a `{sel}` item).
fn quote_value(value: &str, ctx: &ExpandContext, prev: Option<&str>) -> Result<String, String> {
    if ctx.quote == Quote::PowerShell {
        check_wildcards(value, prev)?;
    }
    quote_arg(value, ctx.quote, true)
}

/// Expand `template` with panel context placeholders (`{file}`, `{sel}`,
/// `{dir}`, `{other}`, `{name}`), quoting each substituted value for the
/// target shell. A placeholder with no value refuses the whole command line
/// instead of leaving a hole in it (`rm -rf {dir}/{file}`); `{sel}` falls back
/// to the cursor file and must be a word of its own. In PowerShell the whole
/// word around a placeholder is quoted once, and wildcard characters in a
/// value are refused unless `-LiteralPath` comes just before. Anything else,
/// `{}` included, stays as typed.
pub fn expand_template(template: &str, ctx: &ExpandContext) -> Result<String, String> {
    if !has_placeholder(template) {
        return Ok(template.to_string());
    }
    let mut commands = if ctx.quote == Quote::Unsupported {
        Vec::new()
    } else {
        check_grammar(template, ctx.quote)?
    }
    .into_iter();
    let mut out = String::with_capacity(template.len());
    let mut prev: Option<&str> = None;
    let mut rest = template;
    while !rest.is_empty() {
        let ws = rest.starts_with(|c: char| c.is_ascii_whitespace());
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() != ws)
            .unwrap_or(rest.len());
        let (seg, tail) = rest.split_at(end);
        if ws {
            out.push_str(seg);
        } else {
            if has_placeholder(seg) {
                // `{dir};`: the separator is not part of the word
                let word = seg.trim_end_matches([';', '|', '&']);
                let cmd = commands.next();
                out.push_str(&expand_word(word, prev, cmd.as_deref(), ctx)?);
                out.push_str(&seg[word.len()..]);
            } else {
                out.push_str(seg);
            }
            prev = Some(seg);
        }
        rest = tail;
    }
    Ok(out)
}

/// The alias a command line starts with (its first word) and the rest of the
/// line after it.
pub fn split_call<'a>(input: &'a str, store: &'a AliasStore) -> Option<(&'a AliasEntry, &'a str)> {
    let trimmed = input.trim();
    let (head, tail) = match trimmed.find(char::is_whitespace) {
        Some(i) => (&trimmed[..i], trimmed[i..].trim_start()),
        None => (trimmed, ""),
    };
    store.get(head).map(|e| (e, tail))
}

/// If the first word of `input` is a managed alias, the command line it
/// stands for: its text with the placeholders expanded and what was typed
/// after the name appended. `Ok(None)` when it is no alias; `Err` when a
/// placeholder has no value. One pass only: the result is not expanded
/// again. `ctx` is asked only for an alias that uses a placeholder.
pub fn expand_cmdline(
    input: &str,
    store: &AliasStore,
    ctx: impl FnOnce() -> ExpandContext,
) -> Result<Option<String>, String> {
    let Some((entry, tail)) = split_call(input, store) else {
        return Ok(None);
    };
    let expanded = if is_hdir_only(&entry.cmd) {
        expand_template(&entry.cmd, &ctx())?
    } else {
        entry.cmd.clone()
    };
    Ok(Some(if tail.is_empty() {
        expanded
    } else {
        format!("{expanded} {tail}")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    #[test]
    fn only_the_other_folder_placeholder_points_at_the_other_panel() {
        for t in [
            "cp {sel} {other}",
            "cd {other};ls",
            "diff {file} '{other}'/x",
        ] {
            assert!(names_other_panel(t), "{t}");
        }
        for t in [
            "ls",
            "cp {sel} {dir}",
            "echo {file} {name}",
            "echo {Other} { other }",
        ] {
            assert!(!names_other_panel(t), "{t}");
        }
        // the list the check reads has it
        assert!(PLACEHOLDERS.iter().any(|p| is_other_panel(p)));
    }

    fn text(s: &str) -> Slot {
        Slot::Text(s.to_string())
    }

    fn ctx() -> ExpandContext {
        ExpandContext {
            file: text("my file.txt"),
            selected: vec![text("a b.txt"), text("it's.rs")],
            dir: text("/tmp/work dir"),
            other: text("/tmp/other"),
            name: text("my file"),
            quote: Quote::Sh,
        }
    }

    #[test]
    fn validates_alias_names_and_rejects_reserved_or_unsafe() {
        assert_eq!(validate_name("gs").unwrap(), "gs");
        assert_eq!(validate_name("  my_cmd-2 ").unwrap(), "my_cmd-2");
        assert_eq!(validate_name("_helper").unwrap(), "_helper");

        for bad in [
            "", "   ", "1abc", "a b", "a;rm", "foo=bar", "한글", "h", "H", "cd", "CD", "ssh",
            "local", "alias", "unalias", "function", "source", "exit",
        ] {
            assert!(validate_name(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn reserves_hdir_and_its_own_prefix_in_any_case() {
        for bad in ["hdir", "HDIR", "_hdir_load_aliases", "_HDIR_x", "_hdir_"] {
            assert!(validate_name(bad).is_err(), "should reject {bad:?}");
        }
        assert!(validate_name("hdirs").is_ok());
        assert!(validate_name("_hdi").is_ok());
    }

    #[test]
    fn validates_commands_and_rejects_multiline_or_empty() {
        assert_eq!(
            validate_cmd("  git status -sb  ").unwrap(),
            "git status -sb"
        );
        assert!(validate_cmd("").is_err());
        assert!(validate_cmd("   ").is_err());
        assert!(validate_cmd("echo a\nrm -rf /").is_err());
        assert!(validate_cmd("echo a\r\necho b").is_err());
        assert!(validate_cmd("echo \0").is_err());
    }

    #[test]
    fn upsert_updates_in_place_and_move_by_reorders() {
        let mut s = AliasStore::default();
        assert_eq!(s.upsert("gs", "git status").unwrap(), (0, false));
        assert_eq!(s.upsert("ll", "ls -la").unwrap(), (1, false));
        assert_eq!(s.upsert("gs", "git status -sb").unwrap(), (0, true));
        assert_eq!(s.entries().len(), 2);
        assert_eq!(s.get("gs").unwrap().cmd, "git status -sb");

        assert_eq!(s.move_by(1, -1), Some(0));
        assert_eq!(s.entries()[0].name, "ll");
        assert_eq!(s.move_by(0, -1), None);
        assert_eq!(s.move_by(1, 1), None);
    }

    #[test]
    fn add_refuses_a_used_name_and_edit_renames_in_place() {
        let mut s = AliasStore::default();
        s.add("gs", "git status").unwrap();
        s.add("ll", "ls -la").unwrap();
        s.add("la", "ls -A").unwrap();
        // never silently replaced
        assert!(s.add("gs", "other").is_err());
        assert!(s.add("GS", "other").is_err());
        assert_eq!(s.get("gs").unwrap().cmd, "git status");
        // a new name keeps the place
        s.edit(1, "lsl", "ls -l").unwrap();
        let names: Vec<_> = s.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["gs", "lsl", "la"]);
        // a name another alias uses is refused, a case change of its own is fine
        assert!(s.edit(1, "gs", "x").is_err());
        assert!(s.edit(1, "LA", "x").is_err());
        s.edit(1, "LSL", "ls -l").unwrap();
        assert_eq!(s.entries()[1].name, "LSL");
        assert!(s.edit(9, "zz", "x").is_err());
        let err = with_lang(Lang::En, || s.add("gs", "x").unwrap_err());
        assert!(err.contains("gs"), "{err}");
    }

    #[test]
    fn a_name_that_differs_only_by_case_is_a_second_alias_and_is_refused() {
        let mut s = AliasStore::default();
        s.upsert("Gs", "git status").unwrap();
        assert!(s.upsert("gs", "git status -sb").is_err());
        assert_eq!(s.entries().len(), 1);
        assert_eq!(s.get("Gs").unwrap().cmd, "git status");
    }

    #[test]
    fn a_file_with_two_names_that_differ_by_case_loads_the_first_and_warns() {
        let loaded = parse_aliases_checked(
            "[[alias]]\nname = \"gs\"\ncmd = \"a\"\n[[alias]]\nname = \"GS\"\ncmd = \"b\"\n",
        );
        // the skipped one is lost at the next save: the file is kept aside
        assert!(loaded.broken);
        assert_eq!(loaded.store.entries().len(), 1);
        assert_eq!(loaded.store.get("gs").unwrap().cmd, "a");
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn a_bare_braces_pair_is_not_a_placeholder_and_is_exported() {
        let cmd = r"find . -name x -exec rm {} \;";
        assert!(!is_hdir_only(cmd));
        assert!(is_hdir_only("code --diff {file} {other}"));
        assert!(is_hdir_only("zip -r out.zip {sel}"));
        assert!(is_hdir_only("echo {dir}"));
        assert!(is_hdir_only("echo {name}"));
        assert!(!is_hdir_only("git status -sb"));
        let mut s = AliasStore::default();
        s.upsert("rmx", cmd).unwrap();
        assert!(render_sh(&s).contains(r"alias rmx='find . -name x -exec rm {} \;'"));
        // and it reaches the shell as typed
        assert_eq!(expand_template(cmd, &ctx()).unwrap(), cmd);
    }

    #[test]
    fn toml_round_trip_and_corrupt_file_marks_broken() {
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        s.upsert("diff", "code --diff {file} {other}").unwrap();
        let text = aliases_toml(&s);
        let loaded = parse_aliases_checked(&text);
        assert!(!loaded.broken);
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.store, s);

        let broken = parse_aliases_checked("not valid [[[ toml");
        assert!(broken.broken);
        assert!(!broken.warnings.is_empty());
        assert!(broken.store.is_empty());
    }

    #[test]
    fn renders_shell_scripts_with_cleanup_and_skips_hdir_only() {
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        s.upsert("msg", "echo 'it is ok'").unwrap();
        s.upsert("diff", "code --diff {file} {other}").unwrap();

        let sh = render_sh(&s);
        assert!(sh.contains("_hdir_clear_aliases"));
        assert!(sh.contains("unalias 'gs'"));
        assert!(sh.contains("alias gs='git status -sb'"));
        assert!(sh.contains("alias msg='echo '\\''it is ok'\\'''"));
        assert!(!sh.contains("alias diff="));

        let fish = render_fish(&s);
        assert!(fish.contains("functions -e 'gs'"));
        assert!(fish.contains("alias gs 'git status -sb'"));
        assert!(fish.contains("alias msg 'echo \\'it is ok\\''"));
        assert!(!fish.contains("alias diff "));

        let ps1 = render_ps1(&s);
        assert!(ps1.starts_with('\u{feff}'));
        assert!(ps1.contains("function global:_hdir_clear_aliases"));
        assert!(ps1.contains("_hdir_undo_alias 'gs'"));
        assert!(ps1.contains(
            "_hdir_def_alias 'gs' 'git status -sb @args' 'if ($MyInvocation.ExpectingInput) { $input | git status -sb @args } else { git status -sb @args }'"
        ));
        assert!(!ps1.contains("'diff'"));
    }

    #[test]
    fn powershell_creates_each_alias_apart_so_a_broken_one_cannot_break_the_file() {
        let mut s = AliasStore::default();
        s.upsert("bad1", "echo }").unwrap();
        s.upsert("bad2", "echo 'open").unwrap();
        s.upsert("bad3", "echo hi # note").unwrap();
        s.upsert("good", "echo it's fine").unwrap();
        let ps1 = render_ps1(&s);
        for name in ["bad1", "bad2", "bad3", "good"] {
            assert!(
                ps1.contains(&format!("_hdir_def_alias '{name}' ")),
                "{name}"
            );
        }
        // the text of a command is only ever inside a string, made apart
        assert_eq!(ps1.matches("[scriptblock]::Create(").count(), 2);
        assert!(ps1.contains("catch {"));
        assert!(ps1.contains("Write-Warning"));
        assert!(!ps1.contains("function global:good"));
        assert!(ps1.contains("echo it''s fine @args"));
        // curly quotes also end a single-quoted PowerShell string
        let mut c = AliasStore::default();
        c.upsert("say", "echo \u{2018}x\u{2019}").unwrap();
        assert!(render_ps1(&c).contains("echo \u{2018}\u{2018}x\u{2019}\u{2019} @args"));
    }

    #[test]
    fn powershell_calls_the_real_command_when_the_alias_has_its_name() {
        let mut s = AliasStore::default();
        s.upsert("git", "git --no-pager").unwrap();
        s.upsert("GREP", "grep -n").unwrap();
        s.upsert("gg", "git --no-pager").unwrap();
        let ps1 = render_ps1(&s);
        assert!(ps1.contains("& (_hdir_real ''git'') --no-pager @args"));
        assert!(
            ps1.contains("& (_hdir_real ''GREP'') -n @args")
                || ps1.contains("& (_hdir_real ''grep'') -n @args")
        );
        // another name keeps the plain text
        assert!(
            ps1.contains("else { git --no-pager @args } }'")
                || ps1.contains("else { git --no-pager @args }'")
        );
    }

    #[test]
    fn expands_every_placeholder_quoted_for_the_shell() {
        let c = ctx();
        assert_eq!(
            expand_template("code --diff {file} {other}", &c).unwrap(),
            "code --diff 'my file.txt' '/tmp/other'"
        );
        assert_eq!(
            expand_template("zip -r out.zip {sel}", &c).unwrap(),
            "zip -r out.zip 'a b.txt' 'it'\\''s.rs'"
        );
        assert_eq!(
            expand_template("cp {file} {dir}/{name}.bak", &c).unwrap(),
            "cp 'my file.txt' '/tmp/work dir'/'my file'.bak"
        );
        let ps = ExpandContext {
            quote: Quote::PowerShell,
            ..c
        };
        assert_eq!(
            expand_template("zip -r out.zip {sel}", &ps).unwrap(),
            "zip -r out.zip 'a b.txt' 'it''s.rs'"
        );
        // Korean, a quote and a curly quote in a name
        let odd = ExpandContext {
            file: text("한글 \u{2019}파일\".txt"),
            quote: Quote::PowerShell,
            ..ExpandContext::default()
        };
        assert_eq!(
            expand_template("ls {file}", &odd).unwrap(),
            "ls '한글 \u{2019}\u{2019}파일\".txt'"
        );
    }

    #[test]
    fn the_quoting_follows_the_shell_here_and_is_sh_for_a_server() {
        use crate::cmdline::ShellKind::*;
        for (remote, shell, want) in [
            (false, Posix, Quote::Sh),
            (false, Fish, Quote::Fish),
            (false, PowerShell, Quote::PowerShell),
            (false, Cmd, Quote::Unsupported),
            // a server runs sh whatever this computer's shell is
            (true, PowerShell, Quote::Sh),
            (true, Cmd, Quote::Sh),
            (true, Fish, Quote::Sh),
            (true, Posix, Quote::Sh),
        ] {
            assert_eq!(quote_for(remote, shell), want, "{remote} {shell:?}");
        }
    }

    #[test]
    fn a_dir_with_no_value_is_not_blamed_on_the_other_panel() {
        let none = ExpandContext::default();
        let err = with_lang(Lang::En, || expand_template("ls {dir}", &none).unwrap_err());
        assert!(err.contains("not a folder on disk"), "{err}");
        let err = with_lang(Lang::En, || {
            expand_template("ls {other}", &none).unwrap_err()
        });
        assert!(err.contains("other panel"), "{err}");
    }

    #[test]
    fn fish_gets_its_own_quoting_for_backslashes() {
        let c = ExpandContext {
            file: text("a\\b it's"),
            quote: Quote::Fish,
            ..ExpandContext::default()
        };
        assert_eq!(
            expand_template("ls {file}", &c).unwrap(),
            "ls 'a\\\\b it\\'s'"
        );
    }

    #[test]
    fn sel_falls_back_to_the_cursor_file() {
        let c = ExpandContext {
            selected: Vec::new(),
            ..ctx()
        };
        assert_eq!(expand_template("rm {sel}", &c).unwrap(), "rm 'my file.txt'");
    }

    #[test]
    fn a_placeholder_with_no_value_refuses_the_command() {
        let none = ExpandContext {
            dir: text("/d"),
            ..ExpandContext::default()
        };
        for tpl in [
            "rm -rf {dir}/{file}",
            "echo {sel}",
            "echo {name}",
            "echo {other}",
        ] {
            let err = with_lang(Lang::En, || expand_template(tpl, &none).unwrap_err());
            assert!(
                err.contains('{') && err.contains("nothing was run"),
                "{err}"
            );
        }
        // what is not used does not matter
        assert_eq!(expand_template("echo {dir}", &none).unwrap(), "echo '/d'");
        // the Korean text names the placeholder too
        let ko = with_lang(Lang::Ko, || {
            expand_template("echo {file}", &none).unwrap_err()
        });
        assert!(ko.starts_with("{file}"), "{ko}");
    }

    #[test]
    fn a_name_that_is_not_unicode_is_refused_only_where_it_is_used() {
        let c = ExpandContext {
            file: Slot::NotUnicode,
            selected: vec![text("ok"), Slot::NotUnicode],
            ..ctx()
        };
        let err = with_lang(Lang::En, || expand_template("rm {file}", &c).unwrap_err());
        assert!(err.contains("not valid Unicode"), "{err}");
        assert!(expand_template("rm {sel}", &c).is_err());
        assert_eq!(
            expand_template("ls {dir}", &c).unwrap(),
            "ls '/tmp/work dir'"
        );
    }

    #[test]
    fn real_os_names_become_slots_and_a_lossy_one_does_not() {
        use std::ffi::OsString;
        assert_eq!(
            Slot::from_os(OsString::from("한글.txt").as_os_str()),
            text("한글.txt")
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad = OsString::from_vec(vec![b'a', 0xff, b'b']);
            assert_eq!(Slot::from_os(&bad), Slot::NotUnicode);
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let bad = OsString::from_wide(&[0x61, 0xD800, 0x62]);
            assert_eq!(Slot::from_os(&bad), Slot::NotUnicode);
        }
    }

    #[test]
    fn a_value_that_starts_with_a_dash_gets_dot_slash() {
        let c = ExpandContext {
            file: text("-rf"),
            selected: vec![text("-a"), text("b")],
            name: text("-x"),
            ..ctx()
        };
        assert_eq!(expand_template("rm {file}", &c).unwrap(), "rm './-rf'");
        assert_eq!(expand_template("rm {sel}", &c).unwrap(), "rm './-a' 'b'");
        assert_eq!(expand_template("rm {name}", &c).unwrap(), "rm './-x'");
    }

    #[test]
    fn a_shell_with_no_safe_quoting_refuses_placeholders_only() {
        let c = ExpandContext {
            quote: Quote::Unsupported,
            ..ctx()
        };
        assert!(expand_template("echo {file}", &c).is_err());
        assert_eq!(expand_template("echo plain", &c).unwrap(), "echo plain");
    }

    #[test]
    fn expands_cmdline_aliases_with_args_once() {
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        s.upsert("diff", "code --diff {file} {other}").unwrap();
        s.upsert("ls", "ls {dir} {file}").unwrap();
        s.upsert("du", "du {file}").unwrap();
        s.upsert("chain", "gs").unwrap();
        let ex = |input: &str| expand_cmdline(input, &s, ctx);
        assert_eq!(
            ex("gs --porcelain").unwrap().as_deref(),
            Some("git status -sb --porcelain")
        );
        assert_eq!(
            ex("  diff  ").unwrap().as_deref(),
            Some("code --diff 'my file.txt' '/tmp/other'")
        );
        // what is typed after the name is the user's own text
        assert_eq!(
            ex("ls  -l 'a b'").unwrap().as_deref(),
            Some("ls '/tmp/work dir' 'my file.txt' -l 'a b'")
        );
        // expanded once, not again
        assert_eq!(ex("chain").unwrap().as_deref(), Some("gs"));
        assert_eq!(ex("du").unwrap().as_deref(), Some("du 'my file.txt'"));
        assert_eq!(ex("unknown arg").unwrap(), None);
        assert_eq!(ex("").unwrap(), None);
        // the context is only asked for when a placeholder needs it
        let plain = expand_cmdline("gs", &s, || panic!("no context needed"));
        assert_eq!(plain.unwrap().as_deref(), Some("git status -sb"));
        // a missing value is an error, not a shorter command
        let empty = expand_cmdline("diff", &s, ExpandContext::default);
        assert!(empty.is_err());
    }

    fn ps_ctx() -> ExpandContext {
        ExpandContext {
            file: text("my file.txt"),
            selected: vec![text("a b.txt"), text("it's.rs")],
            dir: text("C:\\w d"),
            other: text("D:\\other"),
            name: text("my file"),
            quote: Quote::PowerShell,
        }
    }

    #[test]
    fn powershell_joins_the_word_around_a_placeholder_and_quotes_it_once() {
        let c = ps_ctx();
        assert_eq!(
            expand_template("cp {dir}/{file} x", &c).unwrap(),
            "cp 'C:\\w d/my file.txt' x"
        );
        assert_eq!(
            expand_template("cp {file} {name}.bak", &c).unwrap(),
            "cp 'my file.txt' 'my file.bak'"
        );
        assert_eq!(
            expand_template("cp --out={dir}\\{name}.txt", &c).unwrap(),
            "cp '--out=C:\\w d\\my file.txt'"
        );
        // sh keeps its own joining
        let sh = ExpandContext {
            quote: Quote::Sh,
            ..ps_ctx()
        };
        assert_eq!(
            expand_template("cp {dir}/{file}", &sh).unwrap(),
            "cp 'C:\\w d'/'my file.txt'"
        );
        // a value that starts a word and a dash
        let dash = ExpandContext {
            file: text("-rf"),
            ..ps_ctx()
        };
        assert_eq!(
            expand_template("rm {file}.x", &dash).unwrap(),
            "rm './-rf.x'"
        );
        assert_eq!(
            expand_template("rm --f={file}", &dash).unwrap(),
            "rm '--f=-rf'"
        );
    }

    #[test]
    fn powershell_refuses_a_word_it_cannot_join_safely() {
        let c = ps_ctx();
        for tpl in [
            "echo \"{file}\"",
            "echo '{file}'",
            "echo ${file}",
            "echo ({file})",
            "echo $({dir})/x",
            "echo {dir}|x",
            "echo {dir}*",
            "echo a,{file}",
        ] {
            let err = with_lang(Lang::En, || expand_template(tpl, &c).unwrap_err());
            assert!(!err.is_empty(), "{tpl}");
        }
        // words with no placeholder are left alone, whatever they hold
        assert_eq!(
            expand_template("echo 'a b' \"c\" $HOME {file}", &c).unwrap(),
            "echo 'a b' \"c\" $HOME 'my file.txt'"
        );
    }

    #[test]
    fn sel_must_be_a_word_of_its_own_in_every_shell() {
        for quote in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            let one = ExpandContext {
                selected: vec![text("only.txt")],
                quote,
                ..ps_ctx()
            };
            for tpl in [
                "cp {other}/{sel}",
                "cp {sel}x",
                "cp x{sel}",
                "echo \"{sel}\"",
                "cp {sel}{sel}",
            ] {
                let err = with_lang(Lang::En, || expand_template(tpl, &one).unwrap_err());
                assert!(err.contains("{sel}"), "{quote:?} {tpl}: {err}");
            }
            assert!(
                expand_template("cp {sel} {other}", &one).is_ok(),
                "{quote:?}"
            );
            assert!(expand_template("echo {sel}", &one).is_ok(), "{quote:?}");
            assert!(expand_template("cp\t{sel}\n", &one).is_ok(), "{quote:?}");
        }
    }

    #[test]
    fn powershell_wildcards_are_refused_unless_literalpath_comes_just_before() {
        let c = ExpandContext {
            file: text("a[1].txt"),
            selected: vec![text("x*.txt")],
            ..ps_ctx()
        };
        let err = with_lang(Lang::En, || {
            expand_template("Remove-Item {file}", &c).unwrap_err()
        });
        assert!(
            err.contains("a[1].txt") && err.contains("-LiteralPath"),
            "{err}"
        );
        assert!(expand_template("Remove-Item {sel}", &c).is_err());
        assert!(expand_template("Remove-Item -Path {file}", &c).is_err());
        assert!(expand_template("echo {dir}/{file}", &c).is_err());
        assert_eq!(
            expand_template("Remove-Item -literalpath {file}", &c).unwrap(),
            "Remove-Item -literalpath 'a[1].txt'"
        );
        assert_eq!(
            expand_template("Remove-Item -LiteralPath {sel}", &c).unwrap(),
            "Remove-Item -LiteralPath 'x*.txt'"
        );
        // the other shells have no such wildcards
        let sh = ExpandContext {
            quote: Quote::Sh,
            ..c
        };
        assert_eq!(expand_template("rm {file}", &sh).unwrap(), "rm 'a[1].txt'");
    }

    #[test]
    fn the_words_of_shells_and_keywords_are_reserved_in_any_case() {
        for bad in [
            "do", "done", "then", "else", "fi", "elif", "case", "esac", "in", "until", "while",
            "for", "if", "select", "function", "time", "command", "builtin", "eval", "exec",
            "test", "true", "false", "source", "alias", "unalias", "set", "return", "exit", "end",
            "begin", "switch", "and", "or", "not", "DONE", "Eval", "Begin",
        ] {
            assert!(validate_name(bad).is_err(), "should reject {bad:?}");
        }
        assert!(validate_name("done2").is_ok() && validate_name("tests").is_ok());
    }

    #[test]
    fn an_entry_skipped_as_invalid_or_duplicate_marks_the_file_for_backup() {
        let dup = parse_aliases_checked(
            "[[alias]]\nname = \"a\"\ncmd = \"x\"\n[[alias]]\nname = \"A\"\ncmd = \"y\"\n",
        );
        assert!(dup.broken && dup.warnings.len() == 1);
        let bad = parse_aliases_checked("[[alias]]\nname = \"1x\"\ncmd = \"x\"\n");
        assert!(bad.broken && bad.store.is_empty());
        let ok = parse_aliases_checked("[[alias]]\nname = \"a\"\ncmd = \"x\"\n");
        assert!(!ok.broken && ok.warnings.is_empty());
    }

    #[test]
    fn the_powershell_script_replaces_builtin_aliases_and_passes_pipe_input() {
        let mut s = AliasStore::default();
        s.add("fs", "findstr /i").unwrap();
        s.add("ls", "ls -Force").unwrap();
        s.add("two", "echo a; echo b").unwrap();
        let ps1 = render_ps1(&s);
        assert!(ps1.contains("Set-Alias -Name $Name"), "{ps1}");
        assert!(ps1.contains("-Scope Global"), "{ps1}");
        assert!(ps1.contains("_hdir_orig"), "{ps1}");
        assert!(
            ps1.contains("'if ($MyInvocation.ExpectingInput) { $input | findstr /i @args } else { findstr /i @args }'"),
            "{ps1}"
        );
        assert!(ps1.contains("_hdir_real ''ls''"), "{ps1}");
        // several parts cannot take the input: plain
        assert!(
            ps1.contains("_hdir_def_alias 'two' 'echo a; echo b @args'"),
            "{ps1}"
        );
    }

    fn try_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(target, link);
        made.is_ok()
    }

    #[test]
    fn a_symlinked_aliases_file_is_written_through_and_the_link_stays() {
        let real_dir = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let real = real_dir.path().join("aliases.toml");
        std::fs::write(&real, "").unwrap();
        if !try_symlink(&real, &aliases_file(dir.path())) {
            eprintln!("skipped: no symlink permission");
            return;
        }
        let mut s = AliasStore::default();
        s.add("gs", "git status").unwrap();
        save_and_export(dir.path(), &s).unwrap();
        assert!(
            std::fs::symlink_metadata(aliases_file(dir.path()))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&real).unwrap(), aliases_toml(&s));
        assert!(
            std::fs::read_to_string(sh_file(dir.path()))
                .unwrap()
                .contains("alias gs=")
        );
    }

    #[test]
    fn only_the_scripts_that_differ_are_rewritten_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AliasStore::default();
        s.add("gs", "git status").unwrap();
        std::fs::write(sh_file(dir.path()), render_sh(&s)).unwrap();
        assert_eq!(regenerate_shell_files(dir.path(), &s).unwrap(), 2);
        assert_eq!(regenerate_shell_files(dir.path(), &s).unwrap(), 0);
        std::fs::write(fish_file(dir.path()), "old").unwrap();
        assert_eq!(regenerate_shell_files(dir.path(), &s).unwrap(), 1);
    }

    #[test]
    fn a_save_never_waits_longer_than_the_exit_does() {
        let total: std::time::Duration = (0..SAVE_ATTEMPTS - 1).map(retry_pause).sum();
        assert!(total < SAVE_WAIT, "{total:?}");
    }

    fn with_quote(quote: Quote) -> ExpandContext {
        ExpandContext { quote, ..ps_ctx() }
    }

    #[test]
    fn text_that_could_run_as_code_is_refused_next_to_a_placeholder_in_every_shell() {
        let shells = [Quote::Sh, Quote::Fish, Quote::PowerShell];
        for q in [Quote::Sh, Quote::Fish] {
            assert!(
                expand_template("cat \\{file}", &with_quote(q)).is_err(),
                "{q:?}"
            );
        }
        for tpl in [
            "cat ${file}",
            "cat `cat {file}`",
            "cat \"a {file} b\"",
            "cat 'a {file} b'",
            "echo $(cat {file})",
            "cat x{file}\"",
            "cat ({file})",
            "cat {file}|wc",
            "cat >{file}",
        ] {
            for q in shells {
                let err = expand_template(tpl, &with_quote(q));
                assert!(err.is_err(), "{q:?} {tpl}: {err:?}");
            }
        }
        for tpl in [
            "echo $(( {name} ))",
            "[[ {name} -eq 1 ]]",
            "echo $[ {name} ]",
        ] {
            for q in [Quote::Sh, Quote::Fish] {
                assert!(expand_template(tpl, &with_quote(q)).is_err(), "{q:?} {tpl}");
            }
        }
        // command substitution is out, spaced or not
        assert!(expand_template("echo $(cat {file} )", &with_quote(Quote::Sh)).is_err());
        // a plain neighbour stays; a leading ~/ is left to sh and fish
        assert_eq!(
            expand_template("cp ~/{name} x@y:{dir}", &with_quote(Quote::Sh)).unwrap(),
            "cp ~/'my file' x@y:'C:\\w d'"
        );
        assert!(expand_template("cp ~/{name}", &with_quote(Quote::PowerShell)).is_err());
        assert!(expand_template("cp a~{name}", &with_quote(Quote::Sh)).is_err());
    }

    #[test]
    fn hostile_names_stay_one_quoted_word() {
        let hostile = [
            "a; echo PWNED #",
            "$(echo PWNED)",
            "`echo PWNED`",
            "a[$(echo PWNED)]",
        ];
        for name in hostile {
            for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
                let c = ExpandContext {
                    file: text(name),
                    quote: q,
                    ..ps_ctx()
                };
                match expand_template("cat {file}", &c) {
                    Ok(line) => {
                        let want = match q {
                            Quote::Sh => format!("cat {}", sh_single_quote(name)),
                            Quote::Fish => format!("cat {}", fish_single_quote(name)),
                            _ => format!("cat {}", ps_single_quote(name)),
                        };
                        assert_eq!(line, want, "{q:?} {name}");
                    }
                    // PowerShell reads [ ] as wildcards
                    Err(_) => assert!(q == Quote::PowerShell && name.contains('['), "{q:?} {name}"),
                }
            }
        }
    }

    #[test]
    fn a_command_that_reads_its_arguments_as_code_gets_no_placeholder() {
        for tpl in [
            "eval echo {file}",
            "EVAL echo {file}",
            "iex {file}",
            "Invoke-Expression {file}",
            "ssh host {file}",
            "su -c {file}",
            "watch cat {file}",
            "wsl ls {file}",
            "cmd /c type {file}",
            "C:\\Windows\\System32\\cmd.exe /c {file}",
            "sh -c {file}",
            "bash -lc {file}",
            "zsh -ec {file}",
            "dash -c \"{name}\"",
            "pwsh -Command {file}",
            "pwsh -c {file}",
            "powershell.exe -co {file}",
            "pwsh -EncodedCommand {file}",
            "pwsh -enc {file}",
            "sudo env FOO=1 sh -c {file}",
            "FOO=1 eval {file}",
            "nohup sudo -u root bash -c {file}",
            "echo hi | xargs sh -c {file}",
            "echo x; eval {file}",
            "true && ssh h {file}",
            "sh -c 'echo {file}'",
        ] {
            for q in [Quote::Sh, Quote::PowerShell] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
        for tpl in ["echo eval {file}", "grep -c x {file}"] {
            let r = expand_template(tpl, &with_quote(Quote::Sh));
            assert!(r.is_ok(), "{tpl}: {r:?}");
        }
    }

    #[test]
    fn several_files_for_a_cmdlet_become_one_array_for_the_parameter_before() {
        let c = with_quote(Quote::PowerShell);
        assert_eq!(
            expand_template("Copy-Item -LiteralPath {sel} -Destination {other}", &c).unwrap(),
            "Copy-Item -LiteralPath 'a b.txt','it''s.rs' -Destination 'D:\\other'"
        );
        assert_eq!(
            expand_template("Remove-Item -Path {sel}", &c).unwrap(),
            "Remove-Item -Path 'a b.txt','it''s.rs'"
        );
        // no parameter before: the second file would bind to another one
        let err = with_lang(Lang::En, || {
            expand_template("Copy-Item {sel} -Destination {other}", &c).unwrap_err()
        });
        assert!(err.contains("{sel}"), "{err}");
        // programs stay separated by spaces; one file is fine anywhere
        assert_eq!(
            expand_template("tar cf out.tar {sel}", &c).unwrap(),
            "tar cf out.tar 'a b.txt' 'it''s.rs'"
        );
        let one = ExpandContext {
            selected: vec![text("one.txt")],
            ..c
        };
        assert_eq!(
            expand_template("Copy-Item {sel} x", &one).unwrap(),
            "Copy-Item 'one.txt' x"
        );
        // the wildcard exemption covers every file
        let wild = ExpandContext {
            selected: vec![text("a[1].txt"), text("b*.txt")],
            ..one
        };
        assert_eq!(
            expand_template("Remove-Item -LiteralPath {sel}", &wild).unwrap(),
            "Remove-Item -LiteralPath 'a[1].txt','b*.txt'"
        );
        assert!(expand_template("Remove-Item -Path {sel}", &wild).is_err());
        if cfg!(windows) {
            assert!(expand_template("cp {sel} {other}", &with_quote(Quote::PowerShell)).is_err());
            assert!(expand_template("Move {sel}", &with_quote(Quote::PowerShell)).is_err());
        }
    }

    #[test]
    fn a_parameter_with_a_colon_value_cannot_hold_a_placeholder_in_powershell() {
        let c = with_quote(Quote::PowerShell);
        assert!(expand_template("Get-Item -Path:{file}", &c).is_err());
        assert!(expand_template("ls Path:{file}", &with_quote(Quote::Sh)).is_ok());
        assert!(expand_template("echo x={dir}", &c).is_ok());
    }

    #[test]
    fn regeneration_reads_the_file_again_and_leaves_a_broken_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AliasStore::default();
        s.add("gs", "git status").unwrap();
        std::fs::write(aliases_file(dir.path()), aliases_toml(&s)).unwrap();
        std::fs::write(sh_file(dir.path()), "old").unwrap();
        assert_eq!(regenerate_from_disk(dir.path()).unwrap(), 3);
        assert_eq!(
            std::fs::read_to_string(sh_file(dir.path())).unwrap(),
            render_sh(&s)
        );
        let bad = tempfile::tempdir().unwrap();
        std::fs::write(aliases_file(bad.path()), "not [[[ toml").unwrap();
        assert_eq!(regenerate_from_disk(bad.path()).unwrap(), 0);
        assert!(!sh_file(bad.path()).exists());
        let none = tempfile::tempdir().unwrap();
        assert_eq!(regenerate_from_disk(none.path()).unwrap(), 0);
    }

    const ACCEPTED: &[&str] = &[
        "git add {file}",
        "git commit -m \"a b\" {file}",
        "code {file}",
        "tar -czf {name}.tgz {sel}",
        "ffmpeg -i {file} {name}.mp4",
        "7z a {name}.7z {sel}",
        "cp {file} {other}",
        "grep -n \"a b\" {file} | less",
        "grep '[[:space:]]' {file}",
        "explorer {dir}",
        "cd {dir} && git status",
        "sort {file} > out.txt 2>&1",
        "sort < {file} >> out.txt",
        "cp {file} {name}_백업.txt",
        "cp {file} {name}-사본.txt",
        "echo a; echo {file} || echo b",
        "cat {file}\n",
    ];

    #[test]
    fn simple_commands_with_placeholders_are_accepted_in_every_shell() {
        for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            for tpl in ACCEPTED {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_ok(), "{q:?} {tpl}: {r:?}");
            }
        }
        for q in [Quote::Sh, Quote::Fish] {
            for tpl in [
                "cat {file} &",
                "sudo chown me {file}",
                "sudo cp {file} .",
                "/usr/bin/git add {file}",
            ] {
                assert!(expand_template(tpl, &with_quote(q)).is_ok(), "{q:?} {tpl}");
            }
        }
        for q in [Quote::Sh, Quote::PowerShell] {
            assert!(expand_template("x=1 ls {file}", &with_quote(q)).is_err());
        }
        assert!(expand_template("Copy-Item {file} x", &with_quote(Quote::Sh)).is_err());
        assert!(expand_template("cat {file} & echo x", &with_quote(Quote::Sh)).is_err());
        // a native call operator before a program path
        let ps = with_quote(Quote::PowerShell);
        assert!(expand_template("& 'C:\\My Tools\\ffmpeg.exe' -i {file}", &ps).is_ok());
        assert!(expand_template("& 'C:\\My Tools\\x.exe' {file}", &ps).is_err());
        assert!(expand_template("Copy-Item {file} {other}", &ps).is_ok());
        assert!(expand_template("& $x {file}", &ps).is_err());
        assert!(expand_template("& ({file})", &ps).is_err());
    }

    #[test]
    fn templates_outside_the_grammar_are_refused_in_every_shell() {
        for tpl in [
            "echo \"$(printf \"Done: {file} ok\")\"",
            "for h in a b; do ssh $h rm {file} ; done",
            "x=$(ssh host cat {file} )",
            "1 | % { iex {file} }",
            "sudo -n ssh host rm {file}",
            "timeout 9 bash -c {file}",
            "$'it\\' {file} x'",
            "$r = Copy-Item {sel}",
            "foreach ($f in 1) { Copy-Item {sel} }",
            "echo <(cat {file})",
            "cat {file} >(wc)",
            "cat << x {file}",
            "echo ${HOME} {file}",
            "echo $[1] {file}",
            "echo $\"x\" {file}",
            "echo ( {file} )",
            "echo { {file} }",
            "grep x {file} [[ y",
            "echo 'a {file}",
            "echo \"a {file}",
            "if true; then cat {file}; fi",
            "while true; do cat {file}; done",
            "Start-Process pwsh {file}",
            "find . -exec sh {file}",
            "env FOO=1 eval {file}",
            "xargs -0 -n1 sh -c {file}",
            "nohup sh -c {file}",
            "adb shell {file}",
            "ssh host ls; cat {file}",
            "source {file}",
            ". {file}",
            "let x={name}",
            "{file} --version",
            "$x {file}",
            "echo \"a\" `x` {file}",
        ] {
            for q in [Quote::Sh, Quote::PowerShell] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
        let ps = with_quote(Quote::PowerShell);
        for tpl in [
            "echo \u{2018}{file}\u{2019}",
            "echo \u{201C}a {file}\u{201D}",
            "echo \"a \u{201E}\" {file}",
            "echo @(1) {file}",
            "echo @{a=1} {file}",
            "echo @'x'@ {file}",
            "pwsh -Command {file}",
            "powershell -NoProfile {file}",
        ] {
            assert!(expand_template(tpl, &ps).is_err(), "{tpl}");
        }
        // without a placeholder the template is left alone
        assert_eq!(
            expand_template("for i in 1 2; do echo $(date); done", &ps).unwrap(),
            "for i in 1 2; do echo $(date); done"
        );
    }

    #[test]
    fn a_comment_cannot_hold_a_placeholder() {
        for tpl in [
            "cp {file} /tmp/b # backup {file}",
            "cat {file} ;# {name}",
            "# {file}",
            "cat {file} ># {name}",
        ] {
            for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
                assert!(expand_template(tpl, &with_quote(q)).is_err(), "{q:?} {tpl}");
            }
        }
        let ps = with_quote(Quote::PowerShell);
        assert!(expand_template("echo a <# {file} #>", &ps).is_err());
        assert!(expand_template("echo a<# {file} #>", &ps).is_err());
        // a # inside a word or inside quotes is only text
        for q in [Quote::Sh, Quote::PowerShell] {
            let tpl = "grep '# x' {file}";
            assert!(expand_template(tpl, &with_quote(q)).is_ok(), "{q:?} {tpl}");
        }
        assert!(expand_template("echo a#b {file}", &with_quote(Quote::Sh)).is_ok());
        // PowerShell also starts a comment right after a string or a comma
        assert!(expand_template("echo 'x'# {file}", &ps).is_err());
        assert!(expand_template("echo a,# {file}", &ps).is_err());
    }

    #[test]
    fn several_files_are_refused_for_a_cmdlet_however_its_command_is_written() {
        let ps = with_quote(Quote::PowerShell);
        for tpl in [
            "echo a;Copy-Item {sel}",
            "echo a|Copy-Item {sel}",
            "echo a&&Copy-Item {sel}",
            "& 'Copy-Item' {sel}",
            "& \"Copy-Item\" {sel}",
            "&'Copy-Item' {sel}",
            "Copy-Item \"x; y\" {sel}",
            "> out.txt Copy-Item {sel}",
            "Microsoft.PowerShell.Management\\Copy-Item {sel}",
            "tar cf a.tar {sel}; Copy-Item {sel}",
        ] {
            let r = expand_template(tpl, &ps);
            assert!(r.is_err(), "{tpl}: {r:?}");
        }
        assert_eq!(
            expand_template("cp.exe {sel} x", &ps).unwrap(),
            "cp.exe 'a b.txt' 'it''s.rs' x"
        );
        assert_eq!(
            expand_template("Copy-Item x y;tar cf out.tar {sel}", &ps).unwrap(),
            "Copy-Item x y;tar cf out.tar 'a b.txt' 'it''s.rs'"
        );
    }

    #[test]
    fn a_separator_may_touch_a_placeholder() {
        for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            for tpl in [
                "cd {dir}; git status",
                "cat {file}| less",
                "find . -name {file}",
            ] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_ok(), "{q:?} {tpl}: {r:?}");
            }
            assert!(expand_template("{file}; ls", &with_quote(q)).is_err());
        }
        assert_eq!(
            expand_template("cat {file}; ls", &with_quote(Quote::Sh)).unwrap(),
            "cat 'my file.txt'; ls"
        );
    }

    #[test]
    fn only_commands_on_the_list_get_a_name_or_read_one_from_a_pipe() {
        for tpl in [
            // through a pipe
            "echo rm {file} | sh",
            "echo rm {file} | sh -c 'sh'",
            "echo rm {file} | bash /dev/fd/0",
            "echo {file} |python3",
            "echo {file} | tcsh",
            "echo {file} | mksh",
            "echo {file} |\nsh",
            "echo {file} | s\\h",
            "echo {file} | taskset -c 0 sh",
            "echo {file} | unbuffer sh",
            "echo {file} | caffeinate -i sh",
            "echo {file} | chroot / sh",
            "echo {file} | env -S 'sh -s'",
            "echo {file} | sudo sh",
            "echo {file} | awk '{system($0)}'",
            "echo {file} | sed e",
            "echo {file} | make -f -",
            "echo {file} | xargs rm",
            "echo {file} | rm x",
            "echo {file} | cat | sh",
            // as an argument
            "sh -c 'cat \"$1\"' _ {file}",
            "sh -c 'eval \"$1\"' _ {file}",
            "python3 -c {file}",
            "perl -e {file}",
            "node -e {file}",
            "php -r {file}",
            "busybox sh -c {file}",
            "awk {file}",
            "bash {file}",
            "sudo -u me cat {file}",
            "sudo sh {file}",
            "mytool {file}",
            "find . -name {file} -exec sh x",
            "tar --to-command=sh -xf {file}",
            "git -c core.pager=x log {file}",
            "git {name}",
            // a file in between
            "echo {file} > r.sh; sh r.sh",
            "echo {file} > r.sh && ./r.sh",
            "cat {file}\nsh",
        ] {
            for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
        for tpl in [
            "echo {file} | % x",
            "echo {file} | ForEach-Object 'Invoke-Expression $_'",
            "echo {file} | node.exe",
            "Start-Process {file}",
        ] {
            let r = expand_template(tpl, &with_quote(Quote::PowerShell));
            assert!(r.is_err(), "{tpl}: {r:?}");
        }
        for tpl in [
            "cat {file} | grep python",
            "cat {file} | sort | uniq -c | head -5 > {name}.txt",
            "find {dir} -name sh",
            "git --no-pager log {file}",
            "cat {file}&",
        ] {
            let r = expand_template(tpl, &with_quote(Quote::Sh));
            assert!(r.is_ok(), "{tpl}: {r:?}");
        }
        assert!(expand_template("cat {file}&", &with_quote(Quote::PowerShell)).is_err());
    }

    #[test]
    fn after_cd_into_the_folder_the_commands_are_the_users_own() {
        for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            for tpl in ["cd {dir} && cargo test", "cd {other}; make all; bash"] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_ok(), "{q:?} {tpl}: {r:?}");
            }
            for tpl in [
                "cd {dir} && make {name}",
                "cd {dir} > x; sh x",
                "cd {dir} | sh",
                "cd {dir} | cat | sh",
            ] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
    }

    #[test]
    fn a_name_cannot_become_an_option() {
        let ps = with_quote(Quote::PowerShell);
        for tpl in ["rg --% x {file}", "tar --% -xf {file}", "cat '--%' {file}"] {
            assert!(expand_template(tpl, &ps).is_err(), "{tpl}");
        }
        for tpl in [
            "vim +{file}",
            "less +{file} x",
            "zip -T -TT{file} a.zip b",
            "grep -f{file} x",
            "tar -x{name}",
        ] {
            for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
                assert!(expand_template(tpl, &with_quote(q)).is_err(), "{q:?} {tpl}");
            }
        }
        for tpl in ["7z x {file} -o{dir}", "cp --target-directory={dir} x"] {
            assert!(
                expand_template(tpl, &with_quote(Quote::Sh)).is_ok(),
                "{tpl}"
            );
        }
        assert!(expand_template("tar --to-command={file} -x", &with_quote(Quote::Sh)).is_err());
    }

    #[test]
    fn a_name_with_a_colon_is_not_a_host_or_an_address() {
        let c = ExpandContext {
            file: text("evil.example:x"),
            name: text("evil.example:x"),
            selected: vec![text("a:b"), text("c")],
            quote: Quote::Sh,
            ..ps_ctx()
        };
        let ex = |t: &str| expand_template(t, &c);
        assert_eq!(ex("tar tf {file}").unwrap(), "tar tf './evil.example:x'");
        assert_eq!(
            ex("tar cf x.tar {sel}").unwrap(),
            "tar cf x.tar './a:b' 'c'"
        );
        assert_eq!(
            ex("tar --file={name}.tar -t").unwrap(),
            "tar --file='./evil.example:x'.tar -t"
        );
        // glued behind other text nothing can be put in front
        assert!(ex("tar cf bak-{name}.tar x").is_err());
        assert_eq!(
            ex("cp {file} bak-{name}").unwrap(),
            "cp './evil.example:x' bak-'evil.example:x'"
        );
    }

    #[test]
    fn variables_that_hold_the_folder_are_refused() {
        for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            for tpl in [
                "cd {dir} && sh -c \"ls $PWD\"",
                "cd {dir} && ssh host \"mkdir -p $PWD\"",
                "cd {dir} && sh -c \"$_\"",
                "cd {dir}; echo $OLDPWD",
                "cp {file} $x",
            ] {
                assert!(expand_template(tpl, &with_quote(q)).is_err(), "{q:?} {tpl}");
            }
            assert!(expand_template("cp {file} $HOME/bak", &with_quote(q)).is_ok());
        }
        let ps = with_quote(Quote::PowerShell);
        assert!(expand_template("cp {file} $env:TEMP", &ps).is_ok());
        assert!(expand_template("cp {file} $env:PWD", &ps).is_err());
        assert!(expand_template("cp {file} $HOMEX", &ps).is_err());
        let sh = with_quote(Quote::Sh);
        assert!(expand_template("grep 'a$' {file}", &sh).is_ok());
    }

    #[test]
    fn normal_templates_that_were_refused() {
        for tpl in [
            "git \"log\" {file}",
            "/usr/bin/sudo cat {file}",
            "tar --checkpoint=100 -cf x.tar {sel}",
            "cd {dir}; ps | awk '{print $1}'",
        ] {
            let r = expand_template(tpl, &with_quote(Quote::Sh));
            assert!(r.is_ok(), "{tpl}: {r:?}");
        }
    }

    #[test]
    fn nothing_is_left_for_a_shell_to_evaluate_again() {
        let all = [Quote::Sh, Quote::Fish, Quote::PowerShell];
        for tpl in [
            // zsh and ksh read these as arithmetic, which runs `a[$(cmd)]`
            "printf '%d' {file}",
            "test {file} -gt 0",
            "[ {file} -eq 1 ]",
            "let {name}",
            "cat {file}; echo $HOME[_]",
            "cat {file}; echo \"$HOME[_]\"",
            "cat {file}; echo $HOME:h",
            // the first word of tar is a group of options
            "tar c{name} out.tar {file} b",
            "tar {name} out.tar {file}",
            "zip -T -qTT {file} a.zip b",
            "mpv --scripts-append={file}",
            "mpv -script {file}",
            "mpv --input-commands={file}",
            "mpv --input-conf {file}",
            // zsh reads the name after -A/-H as an array name with a subscript
            "stat -A {file}",
            "stat -H {file}",
            "zstat -A {file}",
            "zstat -H {file}",
            "stat -A{file}",
            "stat -lA {file}",
            "cd {file} && make",
        ] {
            for q in all {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
        // PowerShell joins quoted and bare pieces into one option
        let ps = with_quote(Quote::PowerShell);
        for tpl in [
            "tar -'-%' -tf {file}",
            "tar -\"-%\" -tf {file}",
            "tar '-'-% -tf {file}",
            "tar '--'% -tf {file}",
        ] {
            assert!(expand_template(tpl, &ps).is_err(), "{tpl}");
        }
        for tpl in [
            "grep 'it''s' {file}",
            "grep --regexp='a b' {file}",
            "echo 'a';cat {file}",
            "echo \"a\"|cat; cat {file}",
        ] {
            let r = expand_template(tpl, &ps);
            assert!(r.is_ok(), "{tpl}: {r:?}");
        }
        for q in all {
            for tpl in [
                "mpv --fs {file}",
                "stat {file}",
                "stat -c %s {file}",
                "stat -f %z {file}",
                "cat \"$HOME\"/x {file}",
                "zip -qr x.zip {sel}",
            ] {
                // a quoted piece followed by text is one word for sh only
                if q == Quote::PowerShell && tpl.contains("\"/") {
                    continue;
                }
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_ok(), "{q:?} {tpl}: {r:?}");
            }
        }
    }

    #[test]
    fn a_unix_name_that_looks_like_a_drive_is_still_a_name() {
        let c = ExpandContext {
            file: text("c:\\evil"),
            quote: Quote::Sh,
            ..ps_ctx()
        };
        assert_eq!(
            expand_template("tar tf {file}", &c).unwrap(),
            "tar tf './c:\\evil'"
        );
        assert_eq!(expand_template("ls {dir}", &c).unwrap(), "ls 'C:\\w d'");
    }

    #[test]
    fn a_wildcard_cannot_bring_in_an_option() {
        // a file called `--checkpoint-action=exec=x` would be one
        for tpl in [
            "tar czf {name}.tgz *",
            "zip -r {name}.zip *",
            "cp *.txt {other}",
            "rg {file} ?",
            "cat [a-z]* {file}",
            "cat -- * {file}",
            "tar cf {name}.tar --check*",
            "tar cf {name}.tar -*/x",
            "tar cf {name}.tar \"\"*",
            "ls {name}*",
        ] {
            for q in [Quote::Sh, Quote::Fish] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_err(), "{q:?} {tpl}: {r:?}");
            }
        }
        for tpl in [
            "tar czf {name}.tgz ./*",
            "cp src/*.txt {other}",
            "cp ~/*.txt {other}",
            "cp $HOME/*.txt {other}",
            "grep -r --include=*.rs x {dir}",
            "find {dir} -name '*.rs'",
            "grep \"a.*b\" {file}",
            "find {dir} -name \\*.rs",
            "cd {dir} && ls *",
        ] {
            for q in [Quote::Sh, Quote::Fish] {
                let r = expand_template(tpl, &with_quote(q));
                assert!(r.is_ok(), "{q:?} {tpl}: {r:?}");
            }
        }
        let sh = ExpandContext {
            dir: text("/w d"),
            ..with_quote(Quote::Sh)
        };
        assert_eq!(
            expand_template("du -sh {dir}/*", &sh).unwrap(),
            "du -sh '/w d'/*"
        );
        assert_eq!(
            expand_template("ls -l {dir}/*.t?t", &sh).unwrap(),
            "ls -l '/w d'/*.t?t"
        );
        // a cmdlet reads the wildcard itself, a program gets no options from it
        let ps = with_quote(Quote::PowerShell);
        assert!(expand_template("Copy-Item *.txt {other}", &ps).is_ok());
        assert!(expand_template("Get-ChildItem {dir}/*.txt", &ps).is_ok());
        assert!(expand_template("tar czf {name}.tgz *", &ps).is_err());
    }

    #[test]
    fn cmd_exe_does_not_read_a_name() {
        let ex = |tpl: &str, name: &str, q: Quote| {
            let c = ExpandContext {
                file: text(name),
                selected: vec![text("ok.txt"), text(name)],
                quote: q,
                ..ps_ctx()
            };
            expand_template(tpl, &c)
        };
        for name in ["x&calc", "x^y", "%USERNAME%", "a|b"] {
            for tpl in [
                "code {file}",
                "Cursor.cmd {sel}",
                "code -g {dir}/{file}",
                "vim {file}",
                "& code {file}",
            ] {
                let r = ex(tpl, name, Quote::PowerShell);
                assert!(r.is_err(), "{tpl} {name}: {r:?}");
            }
            assert!(ex("notepad {file}", name, Quote::PowerShell).is_ok());
            assert!(ex("code {file}", name, Quote::Sh).is_ok());
        }
        for name in ["a b (1).txt", "a;b", "a,b", "a!b", "a=b"] {
            assert!(ex("code {file}", name, Quote::PowerShell).is_ok(), "{name}");
        }
    }

    #[test]
    fn git_may_be_told_the_folder() {
        let sh = with_quote(Quote::Sh);
        for tpl in [
            "git -C {dir} status",
            "git --no-pager -C {dir} log -3",
            "git -C {other} --no-pager diff",
        ] {
            let r = expand_template(tpl, &sh);
            assert!(r.is_ok(), "{tpl}: {r:?}");
        }
        for tpl in [
            "git -C {dir} -c alias.x=!id x",
            "git -C {dir} x",
            "git -C {dir} -C x bisect run {file}",
            "git -c core.pager=x log {file}",
        ] {
            assert!(expand_template(tpl, &sh).is_err(), "{tpl}");
        }
    }

    #[test]
    fn a_name_with_a_plus_is_not_an_editor_command() {
        for q in [Quote::Sh, Quote::PowerShell] {
            let c = ExpandContext {
                file: text("+!touch x"),
                quote: q,
                ..ps_ctx()
            };
            assert_eq!(
                expand_template("vim {file}", &c).unwrap(),
                "vim './+!touch x'"
            );
        }
    }

    #[test]
    fn letters_of_any_script_may_touch_a_placeholder_but_not_other_text() {
        for q in [Quote::Sh, Quote::Fish, Quote::PowerShell] {
            assert_eq!(
                expand_template("cp {file} {name}_백업.txt", &with_quote(q)).unwrap(),
                if q == Quote::PowerShell {
                    "cp 'my file.txt' 'my file_백업.txt'"
                } else {
                    "cp 'my file.txt' 'my file'_백업.txt"
                }
            );
            for tpl in [
                "cp {file} {name}\u{2019}s.txt",
                "cp {file} {name}\u{2013}x.txt",
                "cp {file} {name}\u{00a0}x.txt",
                "cp {file} {name}\u{201c}",
            ] {
                assert!(expand_template(tpl, &with_quote(q)).is_err(), "{q:?} {tpl}");
            }
        }
    }

    #[test]
    fn a_refusal_names_the_word_that_is_not_allowed() {
        for (tpl, word) in [
            ("eval echo {file}", "eval"),
            ("cat {file} | tcsh -f", "tcsh"),
            ("tar --to-command=x -xf {file}", "--to-command=x"),
            ("echo \"{file}\"", "quote"),
        ] {
            let err = with_lang(Lang::En, || {
                expand_template(tpl, &with_quote(Quote::Sh)).unwrap_err()
            });
            assert!(err.contains(word) && !err.contains("sh -c"), "{err}");
        }
    }

    #[test]
    fn save_and_export_writes_toml_and_all_shell_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        save_and_export(dir.path(), &s).unwrap();

        assert!(aliases_file(dir.path()).is_file());
        assert!(sh_file(dir.path()).is_file());
        assert!(fish_file(dir.path()).is_file());
        assert!(ps1_file(dir.path()).is_file());

        let loaded = load_aliases_checked(Some(dir.path()));
        assert!(!loaded.broken);
        assert_eq!(loaded.store, s);
    }
}
