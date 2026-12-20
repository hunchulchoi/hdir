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
    "while", "exit", "return", "source", "set", "unset",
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
    Loaded {
        store,
        warnings,
        broken: false,
    }
}

pub fn load_aliases_checked(dir: Option<&Path>) -> Loaded {
    let Some(dir) = dir else {
        return Loaded::default();
    };
    match std::fs::read_to_string(aliases_file(dir)) {
        Ok(t) => parse_aliases_checked(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
        Err(e) => Loaded {
            store: AliasStore::default(),
            warnings: vec![crate::tr!(
                "aliases.toml 읽기 실패: {e}",
                "aliases.toml could not be read: {e}"
            )],
            broken: true,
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

/// The text of the function body of alias `name` in PowerShell: the command
/// and the arguments the caller gave. An alias named like its own first word
/// (`git` = `git --no-pager`) would call itself for ever: it calls the real
/// application or cmdlet of that name instead.
fn ps_body(name: &str, cmd: &str) -> String {
    let first = cmd.split_whitespace().next().unwrap_or_default();
    if first.eq_ignore_ascii_case(name) {
        let rest = &cmd[first.len()..];
        format!(
            "& (Get-Command -Name {} -CommandType Application,Cmdlet -ErrorAction SilentlyContinue | Select-Object -First 1){rest} @args",
            ps_single_quote(first)
        )
    } else {
        format!("{cmd} @args")
    }
}

/// Generate a PowerShell script (with UTF-8 BOM for Windows PowerShell 5.1)
/// sourced by `shell/hdir.ps1`. Each alias is made apart, in `try`/`catch`,
/// from the text of its command: one with a syntax error (or a `#` that
/// would hide the arguments) is skipped with a warning naming it, and the
/// others still load. Functions are global, so reloading inside `function h`
/// updates the caller's interactive session.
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
        "function global:_hdir_clear_aliases {".into(),
    ];
    for e in exported_entries(store) {
        lines.push(format!(
            "    Remove-Item -Path 'Function:\\{}' -ErrorAction SilentlyContinue",
            e.name
        ));
    }
    lines.push("}".into());
    lines.push("function global:_hdir_def_alias {".into());
    lines.push("    param([string]$Name, [string]$Body)".into());
    lines.push("    try {".into());
    lines.push("        if (Test-Path -LiteralPath \"Alias:$Name\") { Remove-Item -LiteralPath \"Alias:$Name\" -Force -ErrorAction SilentlyContinue }".into());
    lines.push("        $sb = [scriptblock]::Create($Body)".into());
    lines.push("        $splat = $sb.Ast.Find({ param($n) $n -is [System.Management.Automation.Language.VariableExpressionAst] -and $n.Splatted -and $n.VariablePath.UserPath -eq 'args' }, $true)".into());
    lines.push(format!("        if (-not $splat) {{ throw {lost} }}"));
    lines.push("        Set-Item -Path \"Function:\\global:$Name\" -Value $sb".into());
    lines.push("    } catch {".into());
    lines.push(format!(
        "        Write-Warning ({skipped} + \"'$Name': \" + $_.Exception.Message)"
    ));
    lines.push("    }".into());
    lines.push("}".into());
    for e in exported_entries(store) {
        lines.push(format!(
            "_hdir_def_alias {} {}",
            ps_single_quote(&e.name),
            ps_single_quote(&ps_body(&e.name, &e.cmd))
        ));
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

/// Copy an unreadable `aliases.toml` aside as `aliases.toml.bak` (or `.bak.1`,
/// ...) before a save replaces it.
pub fn backup_broken(dir: &Path) -> Result<PathBuf, String> {
    let src = aliases_file(dir);
    let mut dst = dir.join("aliases.toml.bak");
    let mut n = 1usize;
    while dst.exists() {
        dst = dir.join(format!("aliases.toml.bak.{n}"));
        n += 1;
    }
    std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
    Ok(dst)
}

/// Persist `aliases.toml` and regenerate all three shell helper scripts
/// (`aliases.sh`, `aliases.fish`, `aliases.ps1`) atomically.
pub fn save_and_export(dir: &Path, store: &AliasStore) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    crate::config::write_atomic(&aliases_file(dir), &aliases_toml(store))?;
    crate::config::write_atomic(&sh_file(dir), &render_sh(store))?;
    crate::config::write_atomic(&fish_file(dir), &render_fish(store))?;
    crate::config::write_atomic(&ps1_file(dir), &render_ps1(store))?;
    Ok(())
}

/// `value` for the command line of `quote`. A value that starts with `-`
/// gets `./` in front so a command cannot read it as an option.
fn quote_arg(value: &str, quote: Quote) -> Result<String, String> {
    let safe = if value.starts_with('-') {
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

/// Expand `template` with panel context placeholders (`{file}`, `{sel}`,
/// `{dir}`, `{other}`, `{name}`), quoting each substituted value for the
/// target shell. A placeholder with no value refuses the whole command line
/// instead of leaving a hole in it (`rm -rf {dir}/{file}`); `{sel}` falls back
/// to the cursor file. Anything else, `{}` included, stays as typed.
pub fn expand_template(template: &str, ctx: &ExpandContext) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    'next: while !rest.is_empty() {
        for p in PLACEHOLDERS {
            let Some(after) = rest.strip_prefix(p) else {
                continue;
            };
            match *p {
                "{file}" => out.push_str(&quote_arg(slot_text(&ctx.file, p)?, ctx.quote)?),
                "{dir}" => out.push_str(&quote_arg(slot_text(&ctx.dir, p)?, ctx.quote)?),
                "{other}" => out.push_str(&quote_arg(slot_text(&ctx.other, p)?, ctx.quote)?),
                "{name}" => out.push_str(&quote_arg(slot_text(&ctx.name, p)?, ctx.quote)?),
                _ => {
                    let items: &[Slot] = if ctx.selected.is_empty() {
                        std::slice::from_ref(&ctx.file)
                    } else {
                        &ctx.selected
                    };
                    let mut quoted = Vec::with_capacity(items.len());
                    for item in items {
                        quoted.push(quote_arg(slot_text(item, p)?, ctx.quote)?);
                    }
                    out.push_str(&quoted.join(" "));
                }
            }
            rest = after;
            continue 'next;
        }
        let c = rest.chars().next().expect("non-empty");
        out.push(c);
        rest = &rest[c.len_utf8()..];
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
        assert!(!loaded.broken);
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
        assert!(ps1.contains("Remove-Item -Path 'Function:\\gs'"));
        assert!(ps1.contains("_hdir_def_alias 'gs' 'git status -sb @args'"));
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
        assert_eq!(ps1.matches("[scriptblock]::Create(").count(), 1);
        assert!(ps1.contains("catch {"));
        assert!(ps1.contains("Write-Warning"));
        assert!(!ps1.contains("function global:good"));
        assert!(ps1.contains("'echo it''s fine @args'"));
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
        assert!(ps1.contains("Get-Command -Name ''git'' -CommandType Application,Cmdlet"));
        assert!(ps1.contains("Get-Command -Name ''grep'' -CommandType Application,Cmdlet"));
        assert!(ps1.contains("Select-Object -First 1) --no-pager @args'"));
        // another name keeps the plain text
        assert!(ps1.contains("_hdir_def_alias 'gg' 'git --no-pager @args'"));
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
            expand_template("x {file}", &odd).unwrap(),
            "x '한글 \u{2019}\u{2019}파일\".txt'"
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
            expand_template("x {file}", &c).unwrap(),
            "x 'a\\\\b it\\'s'"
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
        let ko = with_lang(Lang::Ko, || expand_template("{file}", &none).unwrap_err());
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
        s.upsert("loop", "loop {file}").unwrap();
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
        assert_eq!(ex("loop").unwrap().as_deref(), Some("loop 'my file.txt'"));
        assert_eq!(ex("unknown arg").unwrap(), None);
        assert_eq!(ex("").unwrap(), None);
        // the context is only asked for when a placeholder needs it
        let plain = expand_cmdline("gs", &s, || panic!("no context needed"));
        assert_eq!(plain.unwrap().as_deref(), Some("git status -sb"));
        // a missing value is an error, not a shorter command
        let empty = expand_cmdline("diff", &s, ExpandContext::default);
        assert!(empty.is_err());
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
