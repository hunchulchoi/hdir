//! Extension associations: rule matching and shell-safe command templates.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AssocRule {
    pub ext: Option<Vec<String>>,
    pub glob: Option<String>,
    pub cmd: String,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub background: bool,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AssocTable {
    rules: Vec<AssocRule>,
}

impl AssocTable {
    /// Validates rules. Invalid rules are dropped (or trimmed) with a warning.
    pub fn from_rules(rules: Vec<AssocRule>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut out = Vec::new();
        for mut rule in rules {
            let mut bad_glob = false;
            if let Some(g) = &rule.glob
                && parse_glob(g).is_none()
            {
                bad_glob = true;
                warnings.push(format!(
                    "assoc: invalid glob {g:?} (cmd {:?}); glob ignored",
                    rule.cmd
                ));
                rule.glob = None;
            }
            if rule
                .ext
                .as_ref()
                .is_some_and(|e| normalized_exts(e).is_empty())
            {
                rule.ext = None;
            }
            if rule.ext.is_none() && rule.glob.is_none() {
                if !bad_glob {
                    warnings.push(format!(
                        "assoc: rule without ext/glob skipped (cmd {:?})",
                        rule.cmd
                    ));
                }
                continue;
            }
            if rule.wait && rule.background {
                warnings.push(format!(
                    "assoc: both wait and background set (cmd {:?}); using wait",
                    rule.cmd
                ));
                rule.background = false;
            }
            out.push(rule);
        }
        (Self { rules: out }, warnings)
    }

    /// First match: glob rules (in order) before ext rules (in order).
    pub fn find(&self, file_name: &OsStr) -> Option<&AssocRule> {
        self.candidates(file_name).into_iter().next()
    }

    /// All matching rules, glob rules first.
    pub fn candidates(&self, file_name: &OsStr) -> Vec<&AssocRule> {
        let name = file_name.to_string_lossy();
        let lower = name.to_lowercase();
        let mut v: Vec<&AssocRule> = self
            .rules
            .iter()
            .filter(|r| {
                r.glob
                    .as_deref()
                    .and_then(parse_glob)
                    .is_some_and(|toks| glob_match(&toks, &name))
            })
            .collect();
        for r in &self.rules {
            let ext_hit = r.ext.as_ref().is_some_and(|e| ext_matches(e, &lower));
            if ext_hit && !v.iter().any(|g| std::ptr::eq(*g, r)) {
                v.push(r);
            }
        }
        v
    }
}

/// The lower-cased name ends in `.<ext>` (with something before the dot).
fn ext_matches(exts: &[String], lower: &str) -> bool {
    normalized_exts(exts)
        .iter()
        .any(|x| lower.len() > x.len() + 1 && lower.ends_with(&format!(".{x}")))
}

/// Whether a rule's `ext` list (case-insensitive) or `glob` (case-sensitive)
/// hits the file name. For rule tables that share assoc's matching.
pub(crate) fn name_matches(ext: Option<&[String]>, glob: Option<&str>, name: &str) -> bool {
    ext.is_some_and(|e| ext_matches(e, &name.to_lowercase()))
        || glob
            .and_then(parse_glob)
            .is_some_and(|toks| glob_match(&toks, name))
}

/// A glob that parses (no unclosed `[`).
pub(crate) fn glob_is_valid(glob: &str) -> bool {
    parse_glob(glob).is_some()
}

/// The `ext` entries without dots, lower-cased, empty ones dropped.
pub(crate) fn clean_exts(exts: &[String]) -> Vec<String> {
    normalized_exts(exts)
}

fn normalized_exts(exts: &[String]) -> Vec<String> {
    exts.iter()
        .map(|e| e.trim_start_matches('.').to_lowercase())
        .filter(|e| !e.is_empty())
        .collect()
}

enum Tok {
    Lit(char),
    Any,
    Star,
    Class {
        neg: bool,
        ranges: Vec<(char, char)>,
    },
}

/// Parses a glob; `None` if malformed (unclosed `[`).
fn parse_glob(pat: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = pat.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => toks.push(Tok::Star),
            '?' => toks.push(Tok::Any),
            '[' => {
                i += 1;
                let neg = matches!(chars.get(i), Some('!' | '^'));
                if neg {
                    i += 1;
                }
                let mut ranges = Vec::new();
                let mut first = true;
                loop {
                    let c = *chars.get(i)?;
                    if c == ']' && !first {
                        break;
                    }
                    first = false;
                    if chars.get(i + 1) == Some(&'-') && chars.get(i + 2).is_some_and(|&e| e != ']')
                    {
                        ranges.push((c, chars[i + 2]));
                        i += 3;
                    } else {
                        ranges.push((c, c));
                        i += 1;
                    }
                }
                toks.push(Tok::Class { neg, ranges });
            }
            c => toks.push(Tok::Lit(c)),
        }
        i += 1;
    }
    Some(toks)
}

fn tok_matches(t: &Tok, c: char) -> bool {
    match t {
        Tok::Lit(l) => *l == c,
        Tok::Any => true,
        Tok::Star => false,
        Tok::Class { neg, ranges } => ranges.iter().any(|&(a, b)| a <= c && c <= b) != *neg,
    }
}

fn glob_match(toks: &[Tok], name: &str) -> bool {
    let s: Vec<char> = name.chars().collect();
    let (mut ti, mut si) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while si < s.len() {
        if matches!(toks.get(ti), Some(Tok::Star)) {
            backtrack = Some((ti, si));
            ti += 1;
        } else if toks.get(ti).is_some_and(|t| tok_matches(t, s[si])) {
            ti += 1;
            si += 1;
        } else if let Some((bt, bs)) = backtrack {
            ti = bt + 1;
            si = bs + 1;
            backtrack = Some((bt, bs + 1));
        } else {
            return false;
        }
    }
    toks[ti..].iter().all(|t| matches!(t, Tok::Star))
}

/// Turns a command template into a POSIX shell script that never contains
/// the file name: `{}` -> `$1` (path), `{dir}` -> `$2`, `{name}` -> `$3`
/// (stem), quoted according to the surrounding quote context
/// (unquoted `"$1"`, inside `"..."` plain `$1`, inside `'...'` `'"$1"'`).
/// `{{`/`}}` are literal braces. If no placeholder is used, ` "$1"` is
/// appended. Best effort for `$(...)`/backtick nesting inside the template.
pub fn render_script(template: &str) -> String {
    #[derive(Clone, Copy, PartialEq)]
    enum Q {
        None,
        Single,
        Double,
    }
    let mut out = String::new();
    let mut used = false;
    let mut q = Q::None;
    let mut rest = template;
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix("{{") {
            out.push('{');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("}}") {
            out.push('}');
            rest = r;
        } else if let Some((r, n)) = [("{}", 1), ("{dir}", 2), ("{name}", 3)]
            .into_iter()
            .find_map(|(p, n)| rest.strip_prefix(p).map(|r| (r, n)))
        {
            match q {
                Q::None => out.push_str(&format!("\"${n}\"")),
                Q::Double => out.push_str(&format!("${n}")),
                Q::Single => out.push_str(&format!("'\"${n}\"'")),
            }
            used = true;
            rest = r;
        } else {
            match (q, c) {
                (Q::None, '\'') => q = Q::Single,
                (Q::None, '"') => q = Q::Double,
                (Q::Single, '\'') | (Q::Double, '"') => q = Q::None,
                (Q::None | Q::Double, '\\') => {
                    // an escaped char never changes the quote state
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                    if let Some(n) = rest.chars().next() {
                        out.push(n);
                        rest = &rest[n.len_utf8()..];
                    }
                    continue;
                }
                _ => {}
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !used {
        out.push_str(" \"$1\"");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Wait,
    Background,
    Foreground,
}

/// A command to run. On Windows it may need a script file, which is written
/// only by [`Plan::prepare`]: that is IO, so not for the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    argv: Vec<OsString>,
    /// Text of a `.ps1`, and where in `argv` its path goes.
    script: Option<(usize, String)>,
}

impl From<Vec<OsString>> for Plan {
    fn from(argv: Vec<OsString>) -> Self {
        Self { argv, script: None }
    }
}

/// Where the scripts of [`Plan::prepare`] lie: a folder in the temp folder that
/// only this user can look into and that nobody can move away while hdir runs,
/// or another user could put a script of theirs in the place of ours before the
/// shell reads it. One for all: a script deletes itself, but its folder would
/// stay when hdir ends before the program does.
#[derive(Debug)]
pub struct Scripts {
    temp: PathBuf,
    folder: Mutex<Option<crate::temp_copy::Folder>>,
    open: AtomicBool,
}

impl Scripts {
    pub fn new(temp: PathBuf) -> Scripts {
        Scripts {
            temp,
            folder: Mutex::new(None),
            open: AtomicBool::new(false),
        }
    }

    fn write(&self, text: &str) -> std::io::Result<PathBuf> {
        let mut folder = self.folder.lock().unwrap_or_else(|e| e.into_inner());
        match self.write_in(&mut folder, text) {
            // a temp folder that cannot hold it (a share, a RAM disk) was emptied
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && folder.is_some() => {
                remove_if_empty(folder.take());
                self.write_in(&mut folder, text)
            }
            done => done,
        }
    }

    fn write_in(
        &self,
        folder: &mut Option<crate::temp_copy::Folder>,
        text: &str,
    ) -> std::io::Result<PathBuf> {
        use std::io::Write as _;
        let dir = match folder {
            Some(dir) => dir,
            none => {
                // (tests change nothing in the real one)
                if !(cfg!(test) && self.temp == std::env::temp_dir()) {
                    remove_empty(&self.temp, Duration::from_secs(60));
                }
                let new = crate::temp_copy::folder(crate::temp_copy::SCRIPTS, &self.temp)?;
                let open = !crate::temp_copy::is_private(&new);
                self.open.store(open, Ordering::Relaxed);
                none.insert(new)
            }
        };
        let mut f = tempfile::Builder::new()
            .prefix("run-")
            .suffix(".ps1")
            .tempfile_in(dir.path())?;
        f.write_all(text.as_bytes())?;
        Ok(f.keep()?.1)
    }

    /// What to say, once, when a script was written where others may be able to
    /// change it: a place that keeps no permissions.
    pub fn note(&self) -> Option<&'static str> {
        self.open.swap(false, Ordering::Relaxed).then(|| {
            crate::i18n::t(
                "임시 폴더에 권한을 지정할 수 없어, 실행용 스크립트는 그 폴더의 권한을 따름",
                "Permissions cannot be set in the temp folder: the script that starts a program follows that folder's",
            )
        })
    }
}

impl Drop for Scripts {
    /// Only an empty folder goes: a program that was just started may not have
    /// read its script yet.
    fn drop(&mut self) {
        let folder = self.folder.get_mut().unwrap_or_else(|e| e.into_inner());
        remove_if_empty(folder.take());
    }
}

fn remove_if_empty(folder: Option<crate::temp_copy::Folder>) {
    if let Some(folder) = folder {
        let _ = std::fs::remove_dir(folder.keep());
    }
}

/// Remove the empty folders of scripts in `temp` that hdirs left which ended
/// before their programs, or broke down. One in use cannot be removed (Windows),
/// and one that is being made is not `old` enough.
fn remove_empty(temp: &Path, old: Duration) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let ours =
            (entry.file_name().to_str()).is_some_and(|n| n.starts_with(crate::temp_copy::SCRIPTS));
        // (not a link: that would be removed)
        let left = ours
            && entry.metadata().is_ok_and(|m| {
                m.is_dir()
                    && (m.modified().ok()).is_some_and(|t| t.elapsed().is_ok_and(|e| e >= old))
            });
        if left {
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

impl Plan {
    /// (There are no scripts.)
    #[cfg(all(test, unix))]
    fn into_argv(self) -> Result<Vec<OsString>, String> {
        self.into_argv_in(&Scripts::new(std::env::temp_dir()))
    }

    #[cfg(test)]
    fn into_argv_in(self, scripts: &Scripts) -> Result<Vec<OsString>, String> {
        self.prepare(scripts).map(|(argv, _)| argv)
    }

    /// The argv, and the temporary script written for it, if any. The script
    /// deletes itself when it runs; a program that did not start or a script
    /// with a syntax error leaves it, so [`remove_script`] it at the end.
    pub fn prepare(self, scripts: &Scripts) -> Result<(Vec<OsString>, Option<PathBuf>), String> {
        let mut argv = self.argv;
        let Some((at, text)) = self.script else {
            return Ok((argv, None));
        };
        let path = scripts.write(&text).map_err(|e| {
            crate::tr!(
                "임시 스크립트를 만들 수 없음: {e}",
                "Could not create temporary script: {e}"
            )
        })?;
        argv.insert(at, path.clone().into_os_string());
        Ok((argv, Some(path)))
    }
}

/// Remove what [`Plan::prepare`] wrote, if it is still there.
pub fn remove_script(script: Option<PathBuf>) {
    if let Some(p) = script {
        let _ = std::fs::remove_file(p);
    }
}

/// Command for running an association. unix: `[shell, "-c", script, "hdir",
/// path, dir, name]` - the path reaches the script only as `$1`/`$2`/`$3`,
/// never as script text. Windows: a PowerShell script that gets them as
/// `$args[0..3]`.
pub fn plan_run(
    rule: &AssocRule,
    path: &Path,
    cwd: &Path,
    shell: &str,
) -> Result<(Plan, RunMode), String> {
    let mode = if rule.wait {
        RunMode::Wait
    } else if rule.background {
        RunMode::Background
    } else {
        RunMode::Foreground
    };
    shell_argv(rule, path, cwd, shell).map(|a| (a, mode))
}

/// The PowerShell counterpart of [`render_script`], for a script run with
/// `-File` and the path, folder and name as `$args[0..3]` (so they are never
/// parsed as code). A placeholder inside `"..."` becomes `$($args[n])`; a
/// bare word holding one becomes a single double-quoted string (PowerShell
/// would otherwise split `{dir}\{name}` into two arguments), with `` ` ``,
/// `"` and `$` of the word escaped. Operators and redirections outside quotes
/// end a word. Placeholders inside `'...'` or in a
/// word that also has quotes cannot be expressed and are refused. `{{`/`}}`
/// are literal braces; without any placeholder ` "$($args[0])"` is appended.
pub fn render_ps(template: &str) -> Result<String, String> {
    const OPS: &[char] = &[';', '|', '&', '(', ')', ','];
    // a real placeholder, not one written with doubled braces
    fn has_placeholder(w: &str) -> bool {
        let mut r = w;
        while !r.is_empty() {
            if r.starts_with("{{") || r.starts_with("}}") {
                r = &r[2..];
            } else if ["{}", "{dir}", "{name}"].iter().any(|p| r.starts_with(p)) {
                return true;
            } else {
                let n = r.chars().next().map_or(1, char::len_utf8);
                r = &r[n..];
            }
        }
        false
    }
    const PH: [(&str, usize); 3] = [("{}", 0), ("{dir}", 1), ("{name}", 2)];
    let refused = || {
        crate::i18n::t(
            "PowerShell: 작은따옴표나 따옴표가 섞인 단어 안의 {}는 쓸 수 없음",
            "PowerShell: {} cannot be used inside a word that mixes quotes",
        )
        .to_string()
    };
    let placeholder = |s: &str| {
        PH.iter()
            .find_map(|(p, n)| s.strip_prefix(p).map(|r| (r.len(), *n)))
    };
    // PowerShell takes `>` as a redirection at the start of a word (maybe after
    // a stream number) and after a quoted string, which a placeholder
    // becomes; in the middle of a bare word (`a->b`) it is text
    let redirects_after = |piece: &str| {
        let stream = matches!(piece, "" | "1" | "2" | "3" | "4" | "5" | "6" | "*");
        let quoted = piece.len() > 1
            && ['"', '\'']
                .iter()
                .any(|&q| piece.starts_with(q) && piece.ends_with(q));
        // the end of a script block, a variable
        let token = piece.ends_with("}}") || piece.starts_with('$');
        stream || quoted || token || PH.iter().any(|(p, _)| piece.ends_with(p))
    };
    let mut out = String::new();
    let mut used = false;
    let mut rest = template;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        // one piece: up to the next whitespace or operator outside quotes.
        // Operators stay bare: `{};` is the path, then a separator, and in
        // `{}>{dir}\\o 2>{dir}\\e` only the paths are quoted
        if OPS.contains(&c) || c == '>' {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let mut end = 0;
        let mut q: Option<char> = None;
        for (i, ch) in rest.char_indices() {
            match q {
                Some(open) if ch == open => q = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => q = Some(ch),
                None if ch.is_whitespace() || OPS.contains(&ch) => break,
                None if ch == '>' && redirects_after(&rest[..i]) => break,
                None => {}
            }
            end = i + ch.len_utf8();
        }
        let word = &rest[..end];
        rest = &rest[end..];
        if !has_placeholder(word) {
            out.push_str(&word.replace("{{", "{").replace("}}", "}"));
            continue;
        }
        used = true;
        if !word.contains(['"', '\'']) {
            // a bare word becomes one "..." string
            out.push('"');
            let mut w = word;
            while let Some(ch) = w.chars().next() {
                if let Some((left, n)) = placeholder(w) {
                    out.push_str(&format!("$($args[{n}])"));
                    w = &w[w.len() - left..];
                } else if w.starts_with("{{") || w.starts_with("}}") {
                    out.push(ch);
                    w = &w[2..];
                } else {
                    if matches!(ch, '`' | '"' | '$') {
                        out.push('`');
                    }
                    out.push(ch);
                    w = &w[ch.len_utf8()..];
                }
            }
            out.push('"');
            continue;
        }
        // quoted parts: only double quotes may hold a placeholder, and only
        // when the word is a single "..." string
        let inner = word
            .strip_prefix('"')
            .and_then(|w| w.strip_suffix('"'))
            .filter(|w| !w.contains('"'))
            .ok_or_else(refused)?;
        out.push('"');
        let mut w = inner;
        while let Some(ch) = w.chars().next() {
            if let Some((left, n)) = placeholder(w) {
                out.push_str(&format!("$($args[{n}])"));
                w = &w[w.len() - left..];
            } else if w.starts_with("{{") || w.starts_with("}}") {
                out.push(ch);
                w = &w[2..];
            } else {
                out.push(ch);
                w = &w[ch.len_utf8()..];
            }
        }
        out.push('"');
    }
    if !used {
        out.push_str(" \"$($args[0])\"");
    }
    Ok(out)
}

/// Exit codes of [`PS_GUARD`].
pub const GUARD_BATCH: i32 = 18501;
pub const GUARD_REDIRECT: i32 = 18502;
pub const GUARD_UNKNOWN: i32 = 18503;

/// What a [`PS_GUARD`] exit code means, for the user.
pub fn guard_msg(code: i32) -> Option<&'static str> {
    match code {
        GUARD_BATCH => Some(crate::i18n::t(
            "실행하지 않음: 이름의 &, ^, %가 배치 파일(.cmd, .bat)이나 cmd에서 명령이 될 수 있음",
            "Not run: the &, ^ or % in the name could become a command in a batch file (.cmd, .bat) or cmd",
        )),
        GUARD_REDIRECT => Some(crate::i18n::t(
            "실행하지 않음: 이름에 [ ]가 있으면 >가 다른 파일에 쓸 수 있음. Set-Content -LiteralPath를 쓰세요",
            "Not run: with [ ] in the name, > could write to another file. Use Set-Content -LiteralPath",
        )),
        GUARD_UNKNOWN => Some(crate::i18n::t(
            "실행하지 않음: 이름에 &, ^, %가 있는데 규칙의 프로그램이 배치 파일인지 확인할 수 없음",
            "Not run: the name has &, ^ or % and it is unclear whether the rule's program is a batch file",
        )),
        _ => None,
    }
}

/// Start of the rule script for [`needs_guard`] names: stops where a file
/// name would not stay a name.
/// - cmd.exe parses what it and batch files are given again, so `a&md,x&.txt`
///   would run `md x`. Only arguments with spaces are quoted, and only in a
///   direct call (not by `Start-Process`, nor for `cmd /c`).
/// - `>` takes its target as a wildcard: `r[1].log` would write `r1.log`.
///
/// Batch files and cmd get only what is known to be safe: constants and the
/// strings [`render_ps`] makes, outside nested blocks (which have their own
/// `$args`), judged by the text they become. Anything else is not run. Rules
/// that hand a name to another interpreter as code (`iex`,
/// `powershell -Command`) are theirs to get right.
///
/// It looks from `Statements[2]` on, its own last line; the rule follows. The
/// script starts with the line that deletes it.
#[cfg_attr(not(windows), allow(dead_code))]
const PS_GUARD: &str = r#"
$hdirStop = & {
  param([string[]]$given, $ast)
  $ErrorActionPreference = 'Stop'
  $var = '\$\(\$args\[(\d)\]\)|\$env:(\w+)|\$\{env:([^}$]+)\}'
  # what an argument becomes; nothing if that is not known
  function Text($e) {
    if ($e -is [System.Management.Automation.Language.CommandParameterAst]) {
      if (-not $e.Argument) { return $e.Extent.Text }
      if ($e.Argument -is [System.Management.Automation.Language.ConstantExpressionAst]) { return $e.ParameterName + $e.Argument.Value }
      return
    }
    if ($e -is [System.Management.Automation.Language.ConstantExpressionAst]) { return [string]$e.Value }
    if ($e -isnot [System.Management.Automation.Language.ExpandableStringExpressionAst] -or $changed) { return }
    # an escaped `$env:X is only text
    if ([regex]::Matches($e.Value, $var).Count -ne $e.NestedExpressions.Count) { return }
    foreach ($x in $e.NestedExpressions) { if ($x.Extent.Text -notmatch "^($var)$") { return } }
    for ($up = $e.Parent; $up; $up = $up.Parent) {
      if ($up -is [System.Management.Automation.Language.ScriptBlockExpressionAst] -or
        $up -is [System.Management.Automation.Language.FunctionDefinitionAst]) { return }
    }
    [regex]::Replace($e.Value, $var, [System.Text.RegularExpressions.MatchEvaluator]{
      param($m)
      if ($m.Groups[1].Success) { $given[[int]$m.Groups[1].Value] }
      else { [Environment]::GetEnvironmentVariable($m.Groups[2].Value + $m.Groups[3].Value) }
    })
  }
  function Kind($e) {
    $name = Text $e
    if (-not $name -or $renamed -or $e.Extent.Text -match '\$args') { return 'unknown' }
    foreach ($f in $own) { if ($f.Name -eq $name -and $f.Extent.EndOffset -le $e.Extent.StartOffset) { return 'ok' } }
    $c = Get-Command -Name $name -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($c.ResolvedCommand) { $c = $c.ResolvedCommand }
    if (-not $c) { return 'unknown' }
    if ($c.Name -eq 'Start-Process') { return 'start' }
    if ($c.CommandType -ne 'Application') { return 'ok' }
    if ($c.Source -match '\\cmd\.exe$') { return 'cmd' }
    if ($c.Source -match '\.(cmd|bat)$') { return 'batch' }
    'ok'
  }
  try {
    $rule = $ast.EndBlock.Statements[2].Extent.StartOffset
    $all = @($ast.FindAll({ $args[0].Extent.StartOffset -ge $rule }, $true))
    $code = $ast.Extent.Text.Substring($rule - $ast.Extent.StartOffset)
    $own = @($ast.EndBlock.Statements | Where-Object { $_ -is [System.Management.Automation.Language.FunctionDefinitionAst] })
    $set = @($all | Where-Object { $_ -is [System.Management.Automation.Language.AssignmentStatementAst] } | ForEach-Object { $_.Left.Extent.Text })
    $set += @($all | Where-Object { $_ -is [System.Management.Automation.Language.ForEachStatementAst] } | ForEach-Object { $_.Variable.Extent.Text })
    $changed = ($set -match 'args|env:') -or $code -match '(?<![${])\benv:|Environment::|SetEnvironmentVariable'
    $renamed = ($set -match 'env:path|alias:|function:') -or $code -match '(?<![${])\benv:|Environment::|alias:|function:|\b(Set-Alias|New-Alias|sal|nal|SetEnvironmentVariable)\b'
    # a single % expands to nothing
    $hot = $given -match '[&^]|%.*%' -or ("$given".Contains('%') -and $code.Contains('%'))
    $wild = "$given$PWD" -match '[\[\]]'
    foreach ($n in $all) {
      if ($n -is [System.Management.Automation.Language.FileRedirectionAst]) {
        if (-not $wild -or $n.Location.Extent.Text -eq '$null') { continue }
        $to = Text $n.Location
        if (-not $to) { return 18502 }
        if (-not [IO.Path]::IsPathRooted($to)) { $to = "$PWD\$($given[1])\$to" }
        if ($to -match '[\[\]]') { return 18502 }
        continue
      }
      if (-not $hot) { continue }
      if ($n -is [System.Management.Automation.Language.InvokeMemberExpressionAst]) {
        if ("$($n.Member)" -match '^(Start|Run|Exec|ShellExecute)$') { return 18503 }
        continue
      }
      if ($n -isnot [System.Management.Automation.Language.CommandAst]) { continue }
      $first = $n.CommandElements[0]
      if ($first -is [System.Management.Automation.Language.ScriptBlockExpressionAst]) { continue }
      $kind = Kind $first
      if ($kind -eq 'start') {
        $b = [System.Management.Automation.Language.StaticParameterBinder]::BindCommand($n, $true).BoundParameters
        $f = $b['FilePath'].Value
        if (-not $f) { return 18503 }
        if ($f.Extent.Text -match '\$args' -and -not $b.ContainsKey('ArgumentList')) { continue }
        $kind = Kind $f
        if ($kind -eq 'batch' -or $kind -eq 'start') { $kind = 'cmd' }
      }
      if ($kind -eq 'ok') { continue }
      # cmd, a batch file or unknown: constants are the rule's own
      $texts = @(); $named = @()
      foreach ($e in @($n.CommandElements | Select-Object -Skip 1)) {
        $text = Text $e
        if ($null -eq $text) { return 18503 }
        $texts += $text
        if ($e -is [System.Management.Automation.Language.ExpandableStringExpressionAst] -and $e.Extent.Text -match '\$args') { $named += $text }
      }
      if ($changed) { return 18503 }
      if ($given[1] -match '[&^]' -and "$texts" -match '%(__)?cd|%=') { return 18501 }
      $odd = @($named -match '[&^]')
      if ($odd -and ($kind -ne 'batch' -or ($odd -notmatch '\s') -or "$texts".Contains('"'))) {
        if ($kind -eq 'unknown') { return 18503 }
        return 18501
      }
      if ("$named".Contains('%') -and ("$texts" -replace '[^%]').Length -gt 1) { return 18501 }
    }
    0
  } catch { 18503 }
} $args $MyInvocation.MyCommand.ScriptBlock.Ast
if ($hdirStop) { exit $hdirStop }
"#;

/// Whether a path has characters [`PS_GUARD`] looks at. The guard takes a
/// noticeable part of a second, so other names go without it.
#[cfg_attr(not(windows), allow(dead_code))]
fn needs_guard(path: &Path) -> bool {
    path.to_string_lossy().contains(['&', '^', '%', '[', ']'])
}

#[cfg(unix)]
fn shell_argv(rule: &AssocRule, path: &Path, cwd: &Path, shell: &str) -> Result<Plan, String> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => cwd,
    };
    Ok(vec![
        OsString::from(shell),
        OsString::from("-c"),
        OsString::from(render_script(&rule.cmd)),
        OsString::from("hdir"),
        path.as_os_str().to_os_string(),
        dir.as_os_str().to_os_string(),
        path.file_stem().unwrap_or_default().to_os_string(),
    ]
    .into())
}

/// Windows: the rule becomes a temporary `.ps1` ([`render_ps`]) that
/// deletes itself first, run with `-File` so the path, folder and name
/// arrive as `$args[0..3]`. `shell` is used when it is a PowerShell, else
/// `pwsh` (or Windows PowerShell).
#[cfg(windows)]
fn shell_argv(rule: &AssocRule, path: &Path, cwd: &Path, shell: &str) -> Result<Plan, String> {
    let body = render_ps(&rule.cmd)?;
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => cwd,
    };
    let guard = if needs_guard(path) || needs_guard(dir) {
        PS_GUARD
    } else {
        ""
    };
    // BOM: Windows PowerShell reads a BOM-less script as the ANSI code page
    let script = format!(
        "\u{feff}Remove-Item -LiteralPath $PSCommandPath -ErrorAction SilentlyContinue\r\n{guard}\r\n{body}\r\n"
    );
    let ps = if matches!(
        Path::new(shell)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("pwsh" | "powershell")
    ) {
        OsString::from(shell)
    } else {
        crate::cmdline::default_shell(None, std::env::var_os("PATH"), true)
    };
    let mut v = vec![ps];
    v.extend(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"].map(OsString::from));
    let at = v.len();
    v.push(path.as_os_str().to_os_string());
    v.push(dir.as_os_str().to_os_string());
    v.push(path.file_stem().unwrap_or_default().to_os_string());
    Ok(Plan {
        argv: v,
        script: Some((at, script)),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultAction {
    View,
    OpenWithSystem,
}

pub fn default_action(preview_is_text: bool) -> DefaultAction {
    if preview_is_text {
        DefaultAction::View
    } else {
        DefaultAction::OpenWithSystem
    }
}

/// Program of the platform's "open with default application" command.
pub fn system_opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        // hands the file to its registered application (ShellExecute)
        "explorer.exe"
    } else {
        "xdg-open"
    }
}

/// Full argv to open `path` with the system default application.
pub fn system_opener_argv(path: &Path) -> Result<Vec<OsString>, String> {
    Ok(vec![
        OsString::from(system_opener()),
        path.as_os_str().to_os_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_rule(exts: &[&str], cmd: &str) -> AssocRule {
        AssocRule {
            ext: Some(exts.iter().map(|s| s.to_string()).collect()),
            glob: None,
            cmd: cmd.into(),
            wait: false,
            background: false,
            name: None,
        }
    }
    fn glob_rule(g: &str, cmd: &str) -> AssocRule {
        AssocRule {
            ext: None,
            glob: Some(g.into()),
            cmd: cmd.into(),
            wait: false,
            background: false,
            name: None,
        }
    }
    fn table(rules: Vec<AssocRule>) -> AssocTable {
        let (t, w) = AssocTable::from_rules(rules);
        assert!(w.is_empty(), "{w:?}");
        t
    }
    fn cmd_of<'a>(t: &'a AssocTable, n: &str) -> Option<&'a str> {
        t.find(OsStr::new(n)).map(|r| r.cmd.as_str())
    }

    #[test]
    fn ext_case_insensitive() {
        let t = table(vec![ext_rule(&["PNG", "jpg"], "view")]);
        assert_eq!(cmd_of(&t, "a.png"), Some("view"));
        assert_eq!(cmd_of(&t, "a.JPG"), Some("view"));
        assert_eq!(cmd_of(&t, "a.gif"), None);
    }

    #[test]
    fn ext_with_leading_dot_in_config_is_tolerated() {
        let t = table(vec![ext_rule(&[".md"], "ed")]);
        assert_eq!(cmd_of(&t, "x.md"), Some("ed"));
    }

    #[test]
    fn glob_before_ext() {
        let t = table(vec![ext_rule(&["txt"], "ext"), glob_rule("*.txt", "glob")]);
        assert_eq!(cmd_of(&t, "a.txt"), Some("glob"));
    }

    #[test]
    fn first_match_wins() {
        let t = table(vec![ext_rule(&["rs"], "one"), ext_rule(&["rs"], "two")]);
        assert_eq!(cmd_of(&t, "a.rs"), Some("one"));
        let t = table(vec![glob_rule("a*", "g1"), glob_rule("*", "g2")]);
        assert_eq!(cmd_of(&t, "abc"), Some("g1"));
    }

    #[test]
    fn multi_part_ext() {
        let t = table(vec![ext_rule(&["tar.gz"], "tgz"), ext_rule(&["gz"], "gz")]);
        assert_eq!(cmd_of(&t, "a.tar.gz"), Some("tgz"));
        assert_eq!(cmd_of(&t, "A.TAR.GZ"), Some("tgz"));
        assert_eq!(cmd_of(&t, "a.gz"), Some("gz"));
        assert_eq!(cmd_of(&t, "a.tgz"), None);
        let t = table(vec![ext_rule(&["gz"], "gz")]);
        assert_eq!(cmd_of(&t, "a.tar.gz"), Some("gz"));
    }

    #[test]
    fn dotfiles_and_no_ext() {
        let t = table(vec![ext_rule(&["bashrc", "gz", "x"], "x")]);
        assert_eq!(cmd_of(&t, ".bashrc"), None);
        assert_eq!(cmd_of(&t, ".gz"), None);
        assert_eq!(cmd_of(&t, "Makefile"), None);
        assert_eq!(cmd_of(&t, "trailingdot."), None);
        assert_eq!(cmd_of(&t, "x.bashrc"), Some("x"));
    }

    #[test]
    fn dotfile_matches_glob() {
        let t = table(vec![glob_rule(".*rc", "rc")]);
        assert_eq!(cmd_of(&t, ".bashrc"), Some("rc"));
    }

    #[test]
    fn glob_basics() {
        let t = table(vec![
            glob_rule("Dockerfile*", "docker"),
            glob_rule("img_?.png", "img"),
            glob_rule("[abc]x", "cls"),
            glob_rule("n[0-9][0-9]", "range"),
            glob_rule("z[!a-c]", "neg"),
        ]);
        assert_eq!(cmd_of(&t, "Dockerfile"), Some("docker"));
        assert_eq!(cmd_of(&t, "Dockerfile.dev"), Some("docker"));
        assert_eq!(cmd_of(&t, "dockerfile"), None);
        assert_eq!(cmd_of(&t, "img_1.png"), Some("img"));
        assert_eq!(cmd_of(&t, "img_12.png"), None);
        assert_eq!(cmd_of(&t, "bx"), Some("cls"));
        assert_eq!(cmd_of(&t, "dx"), None);
        assert_eq!(cmd_of(&t, "n42"), Some("range"));
        assert_eq!(cmd_of(&t, "n4a"), None);
        assert_eq!(cmd_of(&t, "zd"), Some("neg"));
        assert_eq!(cmd_of(&t, "zb"), None);
    }

    #[test]
    fn glob_star_backtracking_and_korean() {
        let t = table(vec![glob_rule("*a*b", "g"), glob_rule("보고서?.*", "k")]);
        assert_eq!(cmd_of(&t, "xxaxxab"), Some("g"));
        assert_eq!(cmd_of(&t, "xxaxxa"), None);
        assert_eq!(cmd_of(&t, "보고서1.docx"), Some("k"));
    }

    #[test]
    fn candidates_order_glob_first() {
        let t = table(vec![
            ext_rule(&["txt"], "e1"),
            glob_rule("*.txt", "g1"),
            ext_rule(&["txt"], "e2"),
            glob_rule("a*", "g2"),
            glob_rule("zzz", "never"),
        ]);
        let c: Vec<&str> = t
            .candidates(OsStr::new("a.txt"))
            .iter()
            .map(|r| r.cmd.as_str())
            .collect();
        assert_eq!(c, ["g1", "g2", "e1", "e2"]);
        assert!(t.candidates(OsStr::new("q.bin")).is_empty());
    }

    #[test]
    fn rule_with_both_ext_and_glob_matches_either() {
        let mut r = ext_rule(&["md"], "both");
        r.glob = Some("README*".into());
        let t = table(vec![r]);
        assert_eq!(cmd_of(&t, "README"), Some("both"));
        assert_eq!(cmd_of(&t, "a.md"), Some("both"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_file_name_matches_by_ext() {
        use std::os::unix::ffi::OsStrExt;
        let t = table(vec![ext_rule(&["txt"], "t")]);
        let name = OsStr::from_bytes(b"\xff\xfe.TXT");
        assert!(t.find(name).is_some());
    }

    #[test]
    fn warnings_for_bad_rules() {
        let mut both = ext_rule(&["a"], "c");
        both.wait = true;
        both.background = true;
        let (t, w) = AssocTable::from_rules(vec![
            AssocRule {
                ext: None,
                glob: None,
                cmd: "x".into(),
                wait: false,
                background: false,
                name: None,
            },
            ext_rule(&[], "empty"),
            glob_rule("[abc", "badglob"),
            both,
            ext_rule(&["ok"], "fine"),
        ]);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w[0].contains('x'), "{}", w[0]);
        assert!(w[2].contains("[abc"), "{}", w[2]);
        // invalid rules dropped; both-flag rule kept (wait wins)
        assert_eq!(cmd_of(&t, "f.ok"), Some("fine"));
        assert_eq!(cmd_of(&t, "f.empty"), None);
        let r = t.find(OsStr::new("z.a")).unwrap();
        assert!(r.wait && !r.background);
    }

    #[test]
    fn toml_plan_example_parses() {
        #[derive(Deserialize)]
        struct Cfg {
            assoc: Vec<AssocRule>,
        }
        let src = r##"
[[assoc]]
ext = ["md", "txt", "rs", "toml"]
cmd = "$EDITOR {}"
[[assoc]]
ext = ["png", "jpg", "pdf"]
cmd = "open {}"
background = true
[[assoc]]
ext = ["sh"]
cmd = "bash {}"
wait = true
[[assoc]]
glob = "Dockerfile*"
cmd = "docker build -f {} ."
name = "build"
"##;
        let cfg: Cfg = toml::from_str(src).unwrap();
        assert_eq!(cfg.assoc.len(), 4);
        let (t, w) = AssocTable::from_rules(cfg.assoc);
        assert!(w.is_empty());
        assert_eq!(cmd_of(&t, "a.PDF"), Some("open {}"));
        assert!(t.find(OsStr::new("a.PDF")).unwrap().background);
        assert!(t.find(OsStr::new("run.sh")).unwrap().wait);
        let d = t.find(OsStr::new("Dockerfile")).unwrap();
        assert_eq!(d.name.as_deref(), Some("build"));
        assert!(!d.wait && !d.background);
    }

    #[cfg(unix)]
    #[test]
    fn script_placeholders_by_quote_context() {
        assert_eq!(render_script("vi {}"), r#"vi "$1""#);
        assert_eq!(render_script("vi \"{}\""), r#"vi "$1""#);
        assert_eq!(render_script("vi '{}'"), r#"vi ''"$1"''"#);
        assert_eq!(render_script("cp {} {}.bak"), r#"cp "$1" "$1".bak"#);
        assert_eq!(
            render_script("mv {} {dir}/{name}.old"),
            r#"mv "$1" "$2"/"$3".old"#
        );
        assert_eq!(
            render_script("echo \"{dir}/{name}.old\""),
            r#"echo "$2/$3.old""#
        );
        // escaped quote does not change the context
        assert_eq!(render_script(r#"echo \" {}"#), r#"echo \" "$1""#);
        assert_eq!(render_script(r#"echo "a\"{}""#), r#"echo "a\"$1""#);
    }

    #[cfg(unix)]
    #[test]
    fn script_braces_unknown_and_auto_append() {
        assert_eq!(render_script("echo {{}} {}"), r#"echo {} "$1""#);
        assert_eq!(render_script("awk '{{print}}' {}"), r#"awk '{print}' "$1""#);
        assert_eq!(render_script("x {unknown} {}"), r#"x {unknown} "$1""#);
        assert_eq!(render_script("lone { and } {}"), r#"lone { and } "$1""#);
        assert_eq!(render_script("less"), r#"less "$1""#);
        assert_eq!(render_script("echo {{x}}"), r#"echo {x} "$1""#);
        // only {name} used: path is still not appended
        assert_eq!(render_script("echo {name}"), r#"echo "$3""#);
    }

    #[cfg(unix)]
    #[test]
    fn plan_run_modes_and_argv() {
        let p = Path::new("/d/a b.sh");
        let cwd = Path::new("/d");
        let mut r = ext_rule(&["sh"], "bash {}");
        let (plan, mode) = plan_run(&r, p, cwd, "/bin/zsh").unwrap();
        let argv = plan.into_argv().unwrap();
        assert_eq!(mode, RunMode::Foreground);
        assert_eq!(
            argv,
            vec![
                OsString::from("/bin/zsh"),
                OsString::from("-c"),
                OsString::from(r#"bash "$1""#),
                OsString::from("hdir"),
                OsString::from("/d/a b.sh"),
                OsString::from("/d"),
                OsString::from("a b"),
            ]
        );
        r.wait = true;
        assert_eq!(plan_run(&r, p, cwd, "sh").unwrap().1, RunMode::Wait);
        r.wait = false;
        r.background = true;
        assert_eq!(plan_run(&r, p, cwd, "sh").unwrap().1, RunMode::Background);
        r.wait = true;
        assert_eq!(plan_run(&r, p, cwd, "sh").unwrap().1, RunMode::Wait);
    }

    #[cfg(unix)]
    #[test]
    fn plan_run_relative_path_dir_falls_back_to_cwd() {
        let r = ext_rule(&["txt"], "ls {dir}");
        let (plan, _) = plan_run(&r, Path::new("file.txt"), Path::new("/cwd"), "sh").unwrap();
        let argv = plan.into_argv().unwrap();
        assert_eq!(argv[5], OsString::from("/cwd"));
        assert_eq!(argv[6], OsString::from("file"));
    }

    #[cfg(unix)]
    #[test]
    fn plan_run_keeps_non_utf8_path_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(OsStr::from_bytes(b"/d/\xff\xfe.txt"));
        let r = ext_rule(&["txt"], "vi {}");
        let (plan, _) = plan_run(&r, p, Path::new("/cwd"), "sh").unwrap();
        let argv = plan.into_argv().unwrap();
        assert_eq!(argv[4].as_bytes(), b"/d/\xff\xfe.txt");
    }

    /// Really executes the argv with /bin/sh: hostile file names must neither
    /// run commands nor split into several words, in every quote context.
    #[cfg(unix)]
    #[test]
    fn hostile_names_are_inert_when_executed() {
        let names = [
            "$(touch pwned)",
            "`touch pwned`",
            "`id`",
            "a'b\"c $HOME",
            "x; touch pwned",
            "한글 파일 & more",
            "-rf",
        ];
        let templates = [
            "printf %s {}",
            "printf %s \"{}\"",
            "printf %s '{}'",
            "printf %s",
            "printf %s \"{dir}/{name}\"|cat",
        ];
        for name in names {
            for tpl in templates {
                let d = tempfile::tempdir().unwrap();
                let f = d.path().join(name);
                std::fs::write(&f, "x").unwrap();
                let r = ext_rule(&[""], tpl);
                let (plan, _) = plan_run(&r, &f, d.path(), "/bin/sh").unwrap();
                let argv = plan.into_argv().unwrap();
                let out = std::process::Command::new(&argv[0])
                    .args(&argv[1..])
                    .current_dir(d.path())
                    .output()
                    .unwrap();
                assert!(!d.path().join("pwned").exists(), "{name:?} via {tpl:?}");
                let stem = f.file_stem().unwrap().to_string_lossy().into_owned();
                let want = if tpl.contains("{dir}") {
                    format!("{}/{}", d.path().display(), stem)
                } else {
                    f.display().to_string()
                };
                assert_eq!(
                    String::from_utf8_lossy(&out.stdout),
                    want,
                    "{name:?} via {tpl:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_rule_runs_as_a_self_deleting_script_with_literal_args() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("a $b;(x) 'q'.txt");
        std::fs::write(&file, "x").unwrap();
        let r = ext_rule(
            &["txt"],
            r"Set-Content -LiteralPath {dir}\out.txt -Value {name}",
        );
        let (plan, _) = plan_run(&r, &file, t.path(), "pwsh").unwrap();
        let (_open, temp) = crate::temp_copy::tests::open_temp();
        let scripts = Scripts::new(temp);
        // planning writes nothing
        assert!(
            plan.script.is_some()
                && !plan
                    .argv
                    .iter()
                    .any(|a| a.to_string_lossy().ends_with(".ps1"))
        );
        let argv = plan.into_argv_in(&scripts).unwrap();
        assert_eq!(
            argv[1..5],
            ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"].map(OsString::from)
        );
        let script = std::path::PathBuf::from(&argv[5]);
        assert!(script.exists());
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status();
        // the Windows gate has PowerShell: a failed start is a failure
        let status = status.unwrap();
        assert!(status.success());
        let got = std::fs::read_to_string(t.path().join("out.txt")).unwrap();
        assert_eq!(
            got.trim_end(),
            "a $b;(x) 'q'",
            "the name stayed text, never code"
        );
        assert!(!script.exists(), "the script deleted itself");
        // a redirection without spaces, to a folder from a file name with odd characters
        let r = ext_rule(&["txt"], r"Get-Content -LiteralPath {}>{dir}\copy.txt");
        let (plan, _) = plan_run(&r, &file, t.path(), "pwsh").unwrap();
        let argv = plan.into_argv_in(&scripts).unwrap();
        let run = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status();
        assert!(run.unwrap().success());
        let copy = std::fs::read_to_string(t.path().join("copy.txt")).unwrap();
        assert_eq!(copy.trim_end(), "x");
        assert_eq!(
            system_opener_argv(&file).unwrap(),
            vec![OsString::from("explorer.exe"), file.into_os_string()]
        );
    }

    /// cmd.exe would run a part of the name; `>` would write elsewhere.
    #[cfg(windows)]
    #[test]
    fn names_that_would_not_stay_names_are_not_run() {
        check_names("pwsh");
    }

    #[cfg(windows)]
    #[test]
    fn names_that_would_not_stay_names_are_not_run_by_windows_powershell() {
        check_names("powershell");
    }

    /// Whatever the console's code page holds: the names go to the batch file
    /// as they are, and it opens the file they mean (HDIR-277).
    #[cfg(windows)]
    #[test]
    fn a_batch_file_opens_names_outside_the_code_page() {
        for ps in ["pwsh", "powershell"] {
            let t = tempfile::tempdir().unwrap();
            let scripts = Scripts::new(t.path().to_path_buf());
            let dir = t.path().join("한글 폴더 é");
            std::fs::create_dir(&dir).unwrap();
            let (tool, got) = (dir.join("도구.cmd"), dir.join("got"));
            std::fs::write(&tool, "@type \"%~1\" > \"%~dp0got\"\r\n").unwrap();
            for name in ["한글 이름.txt", "한글.txt", "é ü.txt", "😀 漢字.txt"] {
                let file = dir.join(name);
                std::fs::write(&file, name).unwrap();
                let cmd = format!("& '{}' {{}}", tool.display());
                let (plan, _) = plan_run(&ext_rule(&["txt"], &cmd), &file, &dir, ps).unwrap();
                let argv = plan.into_argv_in(&scripts).unwrap();
                let o = std::process::Command::new(&argv[0])
                    .args(&argv[1..])
                    .current_dir(&dir)
                    .output()
                    .unwrap();
                assert!(o.status.success(), "{ps} {name}: {o:?}");
                assert_eq!(std::fs::read(&got).unwrap(), name.as_bytes(), "{ps} {name}");
                std::fs::remove_file(&got).unwrap();
            }
        }
    }

    #[cfg(windows)]
    fn check_names(ps: &str) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let scripts = Scripts::new(root.to_path_buf());
        // a batch file, and the folder it is in with an odd name
        std::fs::write(root.join("tool.cmd"), "@echo %* > \"%~dp0ran.txt\"\r\n").unwrap();
        let tool = root.join("tool.cmd").display().to_string();
        let odd = root.join("R&D");
        std::fs::create_dir(&odd).unwrap();
        let ran = root.join("ran.txt");
        let run_in = |dir: &Path, ps: &str, name: &str, cmd: &str| {
            let file = dir.join(name);
            std::fs::write(&file, "x").unwrap();
            let (plan, _) = plan_run(&ext_rule(&["txt"], cmd), &file, dir, ps).unwrap();
            let argv = plan.into_argv_in(&scripts).unwrap();
            let o = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(dir)
                .env("HDIR_T", root)
                .output()
                .unwrap();
            assert!(!Path::new(&argv[5]).exists(), "the script is gone");
            let made = std::fs::read_dir(dir).unwrap().flatten();
            let made: Vec<_> = made
                .filter(|e| e.file_name().to_string_lossy().starts_with("pwned"))
                .collect();
            assert!(made.is_empty(), "{ps} {name} {cmd}: {made:?}");
            (o.status.code().unwrap(), format!("{o:?}"))
        };
        let (tight, spaced) = ("a&md,pwned&b.txt", "a &md pwned &b.txt");
        {
            let run = |name: &str, cmd: &str| run_in(root, ps, name, cmd);
            let refused = |name: &str, cmd: &str, code: i32| {
                let (got, o) = run(name, cmd);
                assert_eq!(got, code, "{ps} {name} {cmd}: {o}");
                assert!(!ran.exists(), "{ps} {name} {cmd}");
            };
            let fine = |name: &str, cmd: &str| {
                let (got, o) = run(name, cmd);
                assert_eq!(got, 0, "{ps} {name} {cmd}: {o}");
            };
            refused(tight, &format!("& '{tool}' {{}}"), GUARD_BATCH);
            refused(tight, r#"& "$env:HDIR_T\tool.cmd" {}"#, GUARD_BATCH);
            refused("%OS%.txt", &format!("& '{tool}' {{}}"), GUARD_BATCH);
            // what is not known to be harmless
            refused(tight, &format!("$t='{tool}'; & $t {{}}"), GUARD_UNKNOWN);
            refused(tight, r"Set-Location {dir}; .\tool.cmd {}", GUARD_BATCH);
            refused(
                spaced,
                "[Diagnostics.Process]::Start('cmd', \"/c {}\")",
                GUARD_UNKNOWN,
            );
            // a name that takes a detour
            for cmd in [
                "$p = \"{}\"; T $p",
                "\"{}\" | % {{ T $_ }}",
                "function f($p) {{ T $p }}; f {}",
                "function f {{ T $args[1] }}; f x {}",
                "& {{ T $args[1] }} x {}",
                "& {{ T {} }} {name}",
                "$env:F = {}; T $env:F",
                "$env:F = {}; T \"$env:F\"",
                "Set-Item env:F {}; cmd /c 'echo %F%'",
                "$env:F = {}; cmd /c 'echo %F%'",
                "foreach ($env:F in {}) {{ cmd /c 'echo %F%' }}",
                "Set-Item Environment::F {}; cmd /c 'echo %F%'",
                "Set-Alias findstr TOOL; findstr {}",
                "$q = 'a\"b'; T $q {}",
                "T ('a\"b') {}",
                "$a = @({}); T @a",
            ] {
                let cmd = cmd
                    .replace("T ", &format!("& '{tool}' "))
                    .replace("TOOL", &format!("'{tool}'"));
                refused(spaced, &cmd, GUARD_UNKNOWN);
            }
            // a folder with a space does not protect a name taken out of it
            let space = root.join("my dir");
            std::fs::create_dir_all(&space).unwrap();
            let code = |dir: &Path, name: &str, cmd: &str| run_in(dir, ps, name, cmd);
            let (got, o) = code(&odd, "ok.txt", "cmd /c 'echo %CD%'; gi -LiteralPath {}");
            assert_eq!(got, GUARD_BATCH, "{ps}: {o}");
            let wild = root.join("w[1]");
            std::fs::create_dir_all(&wild).unwrap();
            let (got, o) = code(&wild, "ok.txt", "Get-Content -LiteralPath {}>o.tmp");
            assert_eq!(got, GUARD_REDIRECT, "{ps}: {o}");
            for leaf in [
                // passed as it is, without the space in the folder's name
                r"$env:ProgramFiles\{name}",
                "(Split-Path -Leaf {})",
                "(Get-Item -LiteralPath {}).Name",
                "([IO.Path]::GetFileName(\"{}\"))",
            ] {
                let (got, o) = run_in(&space, ps, tight, &format!("& '{tool}' {leaf}"));
                assert_eq!(got, GUARD_UNKNOWN, "{ps} {leaf}: {o}");
                assert!(!ran.exists());
            }
            // only text around the name, whatever it looks like
            refused(tight, &format!("& '{tool}' ${{env:{{name}}}}"), GUARD_BATCH);
            for name in [tight, spaced] {
                for cmd in [
                    "cmd /c echo {}".to_string(),
                    r#"cmd /c "echo {}""#.to_string(),
                    format!("Start-Process -Wait '{tool}' {{}}"),
                    format!("start -Wait '{tool}' {{}}"),
                    format!("Start-Process -Wait -FilePath:'{tool}' -ArgumentList {{}}"),
                    r#"Start-Process -Wait -FilePath "$env:HDIR_T\tool.cmd" {}"#.to_string(),
                    format!(r#"& '{tool}' 'a"b' {{}}"#),
                    format!(r#"& '{tool}' -o:'a"b' {{}}"#),
                ] {
                    refused(name, &cmd, GUARD_BATCH);
                }
            }
            // a direct call quotes a name with spaces; ordinary names
            for name in ["ok.txt", "R & D.txt", "100%.txt", spaced] {
                fine(name, &format!("& '{tool}' {{}}"));
                // (the folder's name comes in the console's code page)
                let got = std::fs::read(&ran).unwrap();
                let got = String::from_utf8_lossy(&got);
                assert!(got.contains(name), "{ps} {name}: {got}");
                std::fs::remove_file(&ran).unwrap();
            }
            // a single % is harmless
            fine("100%.txt", &format!("& '{tool}' (Split-Path -Leaf {{}})"));
            std::fs::remove_file(&ran).unwrap();
            // only the argument used counts
            let (got, o) = run_in(&odd, ps, "ok.txt", &format!("& '{tool}' {{name}}"));
            assert_eq!(got, 0, "{ps}: {o}");
            std::fs::remove_file(&ran).unwrap();
            // no batch file: any name is fine
            for cmd in [
                "Get-Content -LiteralPath {} | Set-Content copy.tmp",
                r#"& "$env:SystemRoot\System32\findstr.exe" x {}"#,
                "& {{ Get-Date }}; Get-Item -LiteralPath {}",
                "$x = 1; & \"$env:HDIR_T\\tool.cmd\" ok; gi -LiteralPath {}",
                "function f($p) {{ Get-Item -LiteralPath $p }}; f {}",
                "Start-Process -Wait -WindowStyle Hidden findstr.exe 'x nofile'; gi -LiteralPath {}",
            ] {
                fine(tight, cmd);
            }
            std::fs::remove_file(&ran).unwrap(); // by `tool.cmd ok`
            std::fs::write(root.join("r1.log"), "keep").unwrap();
            let cat = "Get-Content -LiteralPath {}";
            refused("r[1].txt", &format!("{cat}>{{name}}.log"), GUARD_REDIRECT);
            refused(
                "r[1].txt",
                &format!("$f = \"{{name}}.log\"; {cat} > $f"),
                GUARD_REDIRECT,
            );
            assert_eq!(
                std::fs::read_to_string(root.join("r1.log")).unwrap(),
                "keep"
            );
            refused(
                "r[1].txt",
                "$env:F = {name}; gc -LiteralPath {} > \"$env:F.log\"",
                GUARD_REDIRECT,
            );
            for target in [
                r">{dir}\o.tmp",
                ">o.tmp",
                " 2>$null",
                r"|%{{ $_ }}>{dir}\o.tmp",
            ] {
                fine("r[1].txt", &format!("{cat}{target}"));
            }
        }
        for c in [GUARD_BATCH, GUARD_REDIRECT, GUARD_UNKNOWN] {
            assert!(PS_GUARD.contains(&format!("return {c}")) && guard_msg(c).is_some());
        }
    }

    #[test]
    fn only_names_with_special_characters_are_guarded() {
        for c in ['&', '^', '%', '[', ']'] {
            assert!(needs_guard(Path::new(&format!("d{c}r/a.txt"))), "{c}");
        }
        assert!(!needs_guard(Path::new("C:\\한글 폴더\\a (1),'b'.txt")));
    }

    #[test]
    fn a_script_is_written_only_when_the_argv_is_taken() {
        let v = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        let t = tempfile::tempdir().unwrap();
        let scripts = Scripts::new(t.path().to_path_buf());
        let plain = Plan::from(v(&["a"])).into_argv_in(&scripts).unwrap();
        assert_eq!(plain, v(&["a"]));
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
        let plan = Plan {
            argv: v(&["ps", "-File", "x"]),
            script: Some((2, "body".into())),
        };
        let argv = plan.into_argv_in(&scripts).unwrap();
        assert_eq!(
            (&argv[..2], &argv[3..]),
            (&v(&["ps", "-File"])[..], &v(&["x"])[..])
        );
        let script = Path::new(&argv[2]);
        assert_eq!(script.extension(), Some(OsStr::new("ps1")));
        assert_eq!(std::fs::read_to_string(script).unwrap(), "body");
        std::fs::remove_file(script).unwrap();
    }

    /// Two scripts of one hdir lie in one folder. It goes with hdir, unless a
    /// program has not read its script yet.
    #[test]
    fn the_folder_of_the_scripts_goes_at_the_end_when_it_is_empty() {
        for read in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let scripts = Scripts::new(t.path().to_path_buf());
            let (a, b) = (scripts.write("a").unwrap(), scripts.write("b").unwrap());
            assert!(a != b && a.parent() == b.parent());
            assert_eq!(scripts.note(), None);
            remove_script(Some(a));
            if read {
                remove_script(Some(b.clone()));
            }
            drop(scripts);
            assert_eq!(b.exists(), !read);
            let left = std::fs::read_dir(t.path()).unwrap().count();
            assert_eq!(left, usize::from(!read));
        }
    }

    /// (Windows holds it, on a disk of its own.)
    #[cfg(unix)]
    #[test]
    fn a_folder_of_scripts_that_was_taken_away_is_made_again() {
        let t = tempfile::tempdir().unwrap();
        let scripts = Scripts::new(t.path().to_path_buf());
        let first = scripts.write("a").unwrap();
        std::fs::remove_dir_all(first.parent().unwrap()).unwrap();
        let next = scripts.write("b").unwrap();
        assert_eq!(std::fs::read_to_string(next).unwrap(), "b");
    }

    #[test]
    fn only_empty_folders_of_scripts_are_cleared_away() {
        let t = tempfile::tempdir().unwrap();
        for d in ["hdir-assoc-empty", "hdir-assoc-full", "hdir-other", "empty"] {
            std::fs::create_dir(t.path().join(d)).unwrap();
        }
        std::fs::write(t.path().join("hdir-assoc-full").join("run.ps1"), "x").unwrap();
        std::fs::write(t.path().join("hdir-assoc-file.ps1"), "x").unwrap();
        let there = || {
            let all = std::fs::read_dir(t.path()).unwrap();
            let mut all: Vec<_> = all.map(|e| e.unwrap().file_name()).collect();
            all.sort();
            all
        };
        remove_empty(t.path(), Duration::from_secs(3600));
        assert_eq!(there().len(), 5, "too new");
        remove_empty(t.path(), Duration::ZERO);
        let left = [
            "empty",
            "hdir-assoc-file.ps1",
            "hdir-assoc-full",
            "hdir-other",
        ];
        assert_eq!(there(), left);
        remove_empty(&t.path().join("gone"), Duration::ZERO);
    }

    /// In a temp folder where everybody may do everything: nobody else can
    /// change the script, nor put another folder in the place of its own.
    #[cfg(windows)]
    #[test]
    fn a_script_is_closed_and_held_until_hdir_ends() {
        use crate::platform::test_lets_everyone_in as everyone;
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        let scripts = Scripts::new(temp.clone());
        let script = scripts.write("body").unwrap();
        let dir = script.parent().unwrap().to_path_buf();
        assert!(!everyone(&script) && !everyone(&dir));
        assert!(std::fs::rename(&dir, temp.join("away")).is_err(), "held");
        remove_script(Some(script));
        // another hdir clears nothing away that is in use
        remove_empty(&temp, Duration::ZERO);
        assert!(dir.exists());
        assert!(!everyone(&scripts.write("next").unwrap()));
        assert_eq!(scripts.note(), None);
    }

    /// FAT: programs start as before, and it is said once.
    #[cfg(windows)]
    #[test]
    fn a_script_that_cannot_be_closed_is_told_once() {
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        let scripts = Scripts::new(temp);
        crate::temp_copy::NO_RULES.set(true);
        let first = scripts.write("body");
        crate::temp_copy::NO_RULES.set(false);
        assert_eq!(std::fs::read_to_string(first.unwrap()).unwrap(), "body");
        assert!(scripts.note().is_some());
        scripts.write("next").unwrap();
        assert_eq!(scripts.note(), None);
    }

    #[test]
    fn default_actions() {
        assert_eq!(default_action(true), DefaultAction::View);
        assert_eq!(default_action(false), DefaultAction::OpenWithSystem);
    }

    #[cfg(unix)]
    #[test]
    fn system_opener_per_platform() {
        if cfg!(target_os = "macos") {
            assert_eq!(system_opener(), "open");
        } else {
            assert_eq!(system_opener(), "xdg-open");
        }
    }

    #[cfg(unix)]
    #[test]
    fn opener_argv_unix() {
        let argv = system_opener_argv(Path::new("/d/a b.png")).unwrap();
        assert_eq!(
            argv,
            vec![
                OsString::from(system_opener()),
                OsString::from("/d/a b.png")
            ]
        );
    }
}

#[cfg(test)]
mod ps_tests {
    use super::render_ps;

    #[test]
    fn placeholders_become_args_and_bare_words_stay_one_argument() {
        assert_eq!(render_ps("code {}").unwrap(), r#"code "$($args[0])""#);
        assert_eq!(
            render_ps(r"Copy-Item {} {dir}\{name}.old").unwrap(),
            r#"Copy-Item "$($args[0])" "$($args[1])\$($args[2]).old""#
        );
        assert_eq!(
            render_ps(r#"Write-Host "file: {} in {dir}""#).unwrap(),
            r#"Write-Host "file: $($args[0]) in $($args[1])""#
        );
        // literal text of a rewritten word keeps its meaning inside "..."
        assert_eq!(
            render_ps("echo $x{name}`").unwrap(),
            r#"echo "`$x$($args[2])``""#
        );
        assert_eq!(render_ps("notepad").unwrap(), r#"notepad "$($args[0])""#);
        assert_eq!(
            render_ps("echo {{x}} {}").unwrap(),
            r#"echo {x} "$($args[0])""#
        );
        assert_eq!(
            render_ps("echo 'a b' {}").unwrap(),
            r#"echo 'a b' "$($args[0])""#
        );
        // operators stay outside the quotes
        assert_eq!(
            render_ps("notepad {}; Write-Host done").unwrap(),
            r#"notepad "$($args[0])"; Write-Host done"#
        );
        assert_eq!(render_ps("(type {})").unwrap(), r#"(type "$($args[0])")"#);
        assert_eq!(
            render_ps("Get-Content {}|more").unwrap(),
            r#"Get-Content "$($args[0])"|more"#
        );
        assert_eq!(
            render_ps(r"cp {}&echo {dir}\x").unwrap(),
            r#"cp "$($args[0])"&echo "$($args[1])\x""#
        );
        // doubled braces are text, not placeholders: the path is appended
        assert_eq!(
            render_ps("echo {{name}}").unwrap(),
            r#"echo {name} "$($args[0])""#
        );
        assert_eq!(render_ps("echo {{}}").unwrap(), r#"echo {} "$($args[0])""#);
    }

    #[test]
    fn redirections_stay_outside_the_quotes() {
        for (template, want) in [
            (
                r"Get-Content {}>{dir}\out.txt",
                r#"Get-Content "$($args[0])">"$($args[1])\out.txt""#,
            ),
            (r"echo x >>{dir}\log", r#"echo x >>"$($args[1])\log""#),
            (
                r"tool {} 2>{dir}\err",
                r#"tool "$($args[0])" 2>"$($args[1])\err""#,
            ),
            (
                r"tool {} *>{name}.log",
                r#"tool "$($args[0])" *>"$($args[2]).log""#,
            ),
            ("tool {} 2>&1", r#"tool "$($args[0])" 2>&1"#),
            ("tool {}>out 2>&1", r#"tool "$($args[0])">out 2>&1"#),
            (
                r#"tool {}>"{dir}\a b.txt""#,
                r#"tool "$($args[0])">"$($args[1])\a b.txt""#,
            ),
            (
                r"gc {}|%{{ $_ }}>{dir}\o",
                r#"gc "$($args[0])"|%{ $_ }>"$($args[1])\o""#,
            ),
            (r"echo $x>{dir}\o", r#"echo $x>"$($args[1])\o""#),
            // a bare word with `>` in it is text to PowerShell
            ("tool {name}->b", r#"tool "$($args[2])->b""#),
            ("tool a->b {}", r#"tool a->b "$($args[0])""#),
            // inside quotes it is text
            (r#"echo "{} > x""#, r#"echo "$($args[0]) > x""#),
            ("echo 'a>b' {}", r#"echo 'a>b' "$($args[0])""#),
        ] {
            assert_eq!(render_ps(template).unwrap(), want, "{template}");
        }
    }

    #[test]
    fn placeholders_that_cannot_be_expressed_are_refused() {
        for t in ["echo '{}'", r#"echo a"{}"b"#, r#"echo "x"'{}'"#] {
            assert!(render_ps(t).is_err(), "{t}");
        }
    }
}
