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

/// Active panel context used to expand `hdir`-only placeholders (`{}`, `{sel}`,
/// `{dir}`, `{other}`, `{name}`) when running an alias from inside `hdir`.
#[derive(Debug, Clone, Default)]
pub struct ExpandContext<'a> {
    pub file: Option<&'a str>,
    pub selected: &'a [String],
    pub dir: &'a str,
    pub other_dir: Option<&'a str>,
    pub name: Option<&'a str>,
    pub powershell: bool,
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
    "h", "cd", "ssh", "local", "alias", "unalias", "function", "if", "else", "for", "while",
    "exit", "return", "source", "set", "unset",
];

const PLACEHOLDERS: &[&str] = &["{}", "{sel}", "{dir}", "{other}", "{name}"];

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
    if RESERVED_NAMES.contains(&lower.as_str()) {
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

    /// Add or replace an alias by `name`. Returns `(index, updated_existing)`.
    pub fn upsert(&mut self, name: &str, cmd: &str) -> Result<(usize, bool), String> {
        let name = validate_name(name)?;
        let cmd = validate_cmd(cmd)?;
        if let Some(i) = self.entries.iter().position(|e| e.name == name) {
            self.entries[i].cmd = cmd;
            return Ok((i, true));
        }
        self.entries.push(AliasEntry { name, cmd });
        Ok((self.entries.len() - 1, false))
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
        if let Err(why) = store.upsert(&entry.name, &entry.cmd) {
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

fn ps_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("''");
        } else {
            out.push(c);
        }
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

/// Generate a PowerShell script (with UTF-8 BOM for Windows PowerShell 5.1)
/// sourced by `shell/hdir.ps1`. Functions use `global:` so reloading inside
/// `function h` updates the caller's interactive session.
pub fn render_ps1(store: &AliasStore) -> String {
    let mut out =
        String::from("\u{feff}# Generated by hdir from aliases.toml — do not edit by hand.\r\n");
    out.push_str("if (Test-Path Function:_hdir_clear_aliases) {\r\n");
    out.push_str("    _hdir_clear_aliases\r\n");
    out.push_str("}\r\n");
    out.push_str("function global:_hdir_clear_aliases {\r\n");
    for e in exported_entries(store) {
        out.push_str(&format!(
            "    Remove-Item -Path 'Function:\\{}' -ErrorAction SilentlyContinue\r\n",
            e.name
        ));
    }
    out.push_str("}\r\n");
    for e in exported_entries(store) {
        out.push_str(&format!(
            "if (Test-Path 'Alias:{}') {{ Remove-Item -Path 'Alias:{}' -Force -ErrorAction SilentlyContinue }}\r\n",
            e.name, e.name
        ));
        out.push_str(&format!(
            "function global:{} {{ {} @args }}\r\n",
            e.name, e.cmd
        ));
    }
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

fn quote_arg(s: &str, powershell: bool) -> String {
    if powershell {
        ps_single_quote(s)
    } else {
        sh_single_quote(s)
    }
}

/// Expand `template` with panel context placeholders (`{}`, `{sel}`, `{dir}`,
/// `{other}`, `{name}`), quoting each substituted value for the target shell.
pub fn expand_template(template: &str, ctx: &ExpandContext<'_>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{}") {
            if let Some(f) = ctx.file {
                out.push_str(&quote_arg(f, ctx.powershell));
            }
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{sel}") {
            if !ctx.selected.is_empty() {
                let joined: Vec<String> = ctx
                    .selected
                    .iter()
                    .map(|s| quote_arg(s, ctx.powershell))
                    .collect();
                out.push_str(&joined.join(" "));
            } else if let Some(f) = ctx.file {
                out.push_str(&quote_arg(f, ctx.powershell));
            }
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{dir}") {
            out.push_str(&quote_arg(ctx.dir, ctx.powershell));
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{other}") {
            if let Some(o) = ctx.other_dir {
                out.push_str(&quote_arg(o, ctx.powershell));
            }
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{name}") {
            if let Some(n) = ctx.name {
                out.push_str(&quote_arg(n, ctx.powershell));
            }
            rest = after;
        } else {
            let c = rest.chars().next().expect("non-empty");
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// If the first whitespace-separated token of `input` matches a managed alias,
/// return the expanded command (with placeholders expanded and any trailing
/// arguments appended). Single-pass only (no recursive alias expansion).
pub fn expand_cmdline(input: &str, store: &AliasStore, ctx: &ExpandContext<'_>) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (head, tail) = match trimmed.find(char::is_whitespace) {
        Some(i) => (&trimmed[..i], trimmed[i..].trim_start()),
        None => (trimmed, ""),
    };
    let entry = store.get(head)?;
    let expanded = expand_template(&entry.cmd, ctx);
    if tail.is_empty() {
        Some(expanded)
    } else {
        Some(format!("{expanded} {tail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn detects_hdir_only_placeholders() {
        assert!(!is_hdir_only("git status -sb"));
        assert!(is_hdir_only("code --diff {} {other}"));
        assert!(is_hdir_only("zip -r out.zip {sel}"));
        assert!(is_hdir_only("echo {dir}"));
        assert!(is_hdir_only("echo {name}"));
    }

    #[test]
    fn toml_round_trip_and_corrupt_file_marks_broken() {
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        s.upsert("diff", "code --diff {} {other}").unwrap();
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
        s.upsert("diff", "code --diff {} {other}").unwrap();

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
        assert!(ps1.contains("function global:gs { git status -sb @args }"));
        assert!(!ps1.contains("function global:diff"));
    }

    #[test]
    fn expands_cmdline_aliases_with_args_and_placeholders() {
        let mut s = AliasStore::default();
        s.upsert("gs", "git status -sb").unwrap();
        s.upsert("diff", "code --diff {} {other}").unwrap();
        s.upsert("pack", "zip -r out.zip {sel}").unwrap();

        let sel = vec!["a b.txt".to_string(), "it's.rs".to_string()];
        let ctx_sh = ExpandContext {
            file: Some("my file.txt"),
            selected: &sel,
            dir: "/tmp/work dir",
            other_dir: Some("/tmp/other"),
            name: Some("my file"),
            powershell: false,
        };
        assert_eq!(
            expand_cmdline("gs --porcelain", &s, &ctx_sh).as_deref(),
            Some("git status -sb --porcelain")
        );
        assert_eq!(
            expand_cmdline("diff", &s, &ctx_sh).as_deref(),
            Some("code --diff 'my file.txt' '/tmp/other'")
        );
        assert_eq!(
            expand_cmdline("pack", &s, &ctx_sh).as_deref(),
            Some("zip -r out.zip 'a b.txt' 'it'\\''s.rs'")
        );
        assert_eq!(expand_cmdline("unknown arg", &s, &ctx_sh), None);

        let ctx_ps = ExpandContext {
            powershell: true,
            ..ctx_sh
        };
        assert_eq!(
            expand_cmdline("pack", &s, &ctx_ps).as_deref(),
            Some("zip -r out.zip 'a b.txt' 'it''s.rs'")
        );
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
