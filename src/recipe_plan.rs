//! What a recipe will do (HDIR-571, docs/recipes.md §2 and §3): the values put
//! in where no shell reads them, the files a `copy` finds, and the commands as
//! they are run. Nothing here changes anything.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use crate::clock::LocalTime;
use crate::dircmp::NameRule;
use crate::i18n::t;
use crate::recipe_secret::Secrets;
use crate::recipes::{Ask, Part, Template, Var};

/// What the names of a recipe stand for in one run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Values {
    /// The name of the one file that the last `copy` found.
    pub file: Option<OsString>,
    pub date: String,
    /// The names of `ask` and what was typed.
    pub ask: Vec<(String, String)>,
    pub secrets: Secrets,
}

/// Why a text has no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum No {
    /// `{file}`, before a `copy` has looked.
    Later,
    Never(String),
}

/// How `{date}` and `HDIR_DATE` say `at` and the seconds it leaves out.
pub fn date(at: &LocalTime, secs: u32) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{secs:02}",
        at.year, at.month, at.day, at.hour, at.minute
    )
}

/// Whether `typed` can be the value of `ask`; else why not.
pub fn answer(ask: &Ask, typed: &str) -> Result<(), String> {
    let label = &ask.label;
    if typed.trim().is_empty() {
        return Err(crate::tr!(
            "{label}: 비워 둘 수 없음",
            "{label}: cannot be empty"
        ));
    }
    if typed.contains('\0') {
        return Err(crate::tr!(
            "{label}: 쓸 수 없는 글자(NUL)가 있음",
            "{label}: has a character that cannot be used (NUL)"
        ));
    }
    Ok(())
}

/// The name that a recipe writes for `var`.
fn name_of(var: &Var) -> &str {
    match var {
        Var::File => "file",
        Var::Date => "date",
        Var::Ask(name) => name,
    }
}

impl Values {
    fn get(&self, var: &Var) -> Result<&OsStr, No> {
        match var {
            Var::File => self.file.as_deref().ok_or(No::Later),
            Var::Date => Ok(OsStr::new(&self.date)),
            Var::Ask(name) => (self.ask.iter())
                .find(|(n, _)| n == name)
                .map(|(_, v)| OsStr::new(v))
                .ok_or(No::Later),
        }
    }

    /// The variables of a command.
    pub fn env(&self) -> Vec<(String, OsString)> {
        let own = [Var::File, Var::Date].into_iter();
        let asked = self.ask.iter().map(|(n, _)| Var::Ask(n.clone()));
        own.chain(asked)
            .filter_map(|v| Some((v.env(), self.get(&v).ok()?.to_os_string())))
            .collect()
    }

    /// The value of `var` where it is to be a part of one name.
    fn in_a_name(&self, var: &Var) -> Result<&OsStr, No> {
        let value = self.get(var)?;
        let bad = |c: char| matches!(c, '/' | '\\') || c.is_control();
        if value.to_string_lossy().contains(bad) {
            let name = name_of(var);
            return Err(No::Never(crate::tr!(
                "{{{name}}}의 값은 경로에 쓸 수 없음 (/, \\, 줄바꿈 없이)",
                "the value of {{{name}}} cannot stand in a path (no /, \\ or line breaks)"
            )));
        }
        Ok(value)
    }

    /// `text` as a path: a value is a part of one name in it, never a way to
    /// another folder.
    pub fn path(&self, text: &Template) -> Result<OsString, No> {
        let mut out = OsString::new();
        for part in &text.0 {
            match part {
                Part::Text(t) => out.push(t),
                Part::Var(v) => out.push(self.in_a_name(v)?),
            }
        }
        // (`..` may come together from a dot of the recipe and one of a value)
        if out.to_string_lossy().split('/').any(is_dots) {
            return Err(No::Never(dots_msg()));
        }
        Ok(out)
    }

    /// `text` as an address: a value is letters in it, whatever they are.
    pub fn url(&self, text: &Template) -> Result<String, No> {
        let mut out = String::new();
        for part in &text.0 {
            match part {
                Part::Text(t) => out.push_str(t),
                Part::Var(v) => {
                    for b in self.get(v)?.as_encoded_bytes() {
                        if b.is_ascii_alphanumeric() || b"-._~".contains(b) {
                            out.push(char::from(*b));
                        } else {
                            out.push_str(&format!("%{b:02X}"));
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// `text` with the values in it, only to be shown.
    pub fn said(&self, text: &Template) -> Result<String, No> {
        let mut out = String::new();
        for part in &text.0 {
            match part {
                Part::Text(t) => out.push_str(t),
                Part::Var(v) => out.push_str(&self.get(v)?.to_string_lossy()),
            }
        }
        Ok(out)
    }

    /// `text` as the name of a container.
    pub fn container(&self, text: &Template) -> Result<String, No> {
        let name = self.said(text)?;
        if crate::recipes::is_container(&name) {
            return Ok(name);
        }
        // (without it, as below)
        let why = t(
            "값을 넣은 이름이 컨테이너 이름이 아님",
            "with its values this is not the name of a container",
        );
        Err(No::Never(why.into()))
    }

    /// `text` as the whole name of a service.
    pub fn unit(&self, text: &Template) -> Result<String, No> {
        let unit = crate::recipes::unit_name(&self.said(text)?);
        if crate::services::valid_unit(&unit) {
            Ok(unit)
        } else {
            // (without it: a value may be in it, and this goes into the
            // record of failures)
            let why = t(
                "값을 넣은 이름이 서비스 이름이 아님",
                "with its values this is not the name of a service",
            );
            Err(No::Never(why.into()))
        }
    }

    /// `text` as names to look for: `*` and `?` stand for others only where the
    /// recipe has them, not in a value.
    pub fn pattern(&self, text: &Template) -> Result<Pattern, No> {
        let mut parts = vec![Vec::new()];
        let last = |parts: &mut Vec<Vec<Tok>>, tok| {
            if let Some(p) = parts.last_mut() {
                p.push(tok);
            }
        };
        for part in &text.0 {
            match part {
                Part::Text(t) => {
                    for c in t.chars() {
                        match c {
                            '/' => parts.push(Vec::new()),
                            '*' => last(&mut parts, Tok::Any),
                            '?' => last(&mut parts, Tok::One),
                            c => last(&mut parts, Tok::Is(c)),
                        }
                    }
                }
                Part::Var(v) => {
                    let value = self.in_a_name(v)?.to_string_lossy();
                    // (`D:x` is a place on another drive)
                    if cfg!(windows) && value.contains(':') {
                        let name = name_of(v);
                        return Err(No::Never(crate::tr!(
                            "{{{name}}}의 값에 : 는 쓸 수 없음",
                            "the value of {{{name}}} cannot have a :"
                        )));
                    }
                    for c in value.chars() {
                        last(&mut parts, Tok::Is(c));
                    }
                }
            }
        }
        parts.retain(|p| !p.is_empty() && p[..] != [Tok::Is('.')]);
        if parts.is_empty() || parts.iter().any(|p| p[..] == [Tok::Is('.'); 2]) {
            return Err(No::Never(dots_msg()));
        }
        Ok(Pattern { parts })
    }
}

/// Whether `name` would lead elsewhere where the system takes more than `/`
/// for a way.
fn is_a_way(name: &str, windows: bool) -> bool {
    windows && name.contains(['\\', ':'])
}

fn is_dots(part: &str) -> bool {
    part == "." || part == ".."
}

fn dots_msg() -> String {
    t(
        "값을 넣은 경로가 다른 폴더를 가리킴 (. 또는 ..)",
        "with its values the path leads to another folder (. or ..)",
    )
    .into()
}

/// One letter of a name to look for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    /// `*`
    Any,
    /// `?`
    One,
    Is(char),
}

/// Names to look for, folder by folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    parts: Vec<Vec<Tok>>,
}

/// How names with stars are compared: as they are written, but for what one
/// name may look like on this system.
fn rule() -> NameRule {
    NameRule {
        fold_case: cfg!(windows),
        nfc: cfg!(target_os = "macos"),
    }
}

/// The letters of `part`, if nothing in it stands for others.
fn literal(part: &[Tok]) -> Option<String> {
    part.iter()
        .map(|t| match t {
            Tok::Is(c) => Some(*c),
            Tok::Any | Tok::One => None,
        })
        .collect()
}

/// `part` with its letters as [`rule`] compares them.
fn folded(part: &[Tok]) -> Vec<Tok> {
    let mut out = Vec::new();
    for run in part.chunk_by(|a, b| matches!((a, b), (Tok::Is(_), Tok::Is(_)))) {
        match literal(run) {
            Some(text) => out.extend(rule().fold(&text).chars().map(Tok::Is)),
            None => out.extend_from_slice(run),
        }
    }
    out
}

/// Whether the whole of `name` fits `part`, both folded.
fn fits(part: &[Tok], name: &[char]) -> bool {
    if name.first() == Some(&'.') && part.first() != Some(&Tok::Is('.')) {
        return false;
    }
    let (mut p, mut n) = (0, 0);
    // where the last star was, and how much of the name it has taken
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match part.get(p) {
            Some(Tok::Any) => {
                star = Some((p, n));
                p += 1;
            }
            Some(Tok::One) => (p, n) = (p + 1, n + 1),
            Some(Tok::Is(c)) if *c == name[n] => (p, n) = (p + 1, n + 1),
            _ => {
                let Some((at, taken)) = star else {
                    return false;
                };
                star = Some((at, taken + 1));
                (p, n) = (at + 1, taken + 1);
            }
        }
    }
    part[p..].iter().all(|t| *t == Tok::Any)
}

/// A file that a `copy` found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Found {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// What is below the base now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Look {
    pub files: Vec<Found>,
    /// Things of such a name that are no files: folders, links.
    pub others: usize,
    /// Ways that were left out: they lead out of the base.
    pub outside: usize,
}

/// More than this many files are not sent by one step.
const MAX_FILES: usize = 10_000;

/// What fits `pattern` below `base`, by name. `inside`: a link that leads out
/// of the base is not followed. Blocks: a worker only.
pub fn look(
    base: &Path,
    inside: bool,
    pattern: &Pattern,
    cancel: &AtomicBool,
) -> Result<Look, String> {
    let failed = |p: &Path, e: std::io::Error| {
        let p = crate::compare_view::sanitize(&crate::platform::shown(p));
        crate::tr!("{p}: 읽을 수 없음: {e}", "{p}: cannot be read: {e}")
    };
    if !std::fs::metadata(base)
        .map_err(|e| failed(base, e))?
        .is_dir()
    {
        let base = crate::compare_view::sanitize(&crate::platform::shown(base));
        return Err(crate::tr!(
            "base가 폴더가 아님: {base}",
            "base is not a folder: {base}"
        ));
    }
    // (what a link in the way means is asked of the system)
    let home = match inside {
        true => Some(std::fs::canonicalize(base).map_err(|e| failed(base, e))?),
        false => None,
    };
    let leads_out = |folder: &Path| -> std::io::Result<bool> {
        match &home {
            Some(home) => Ok(!std::fs::canonicalize(folder)?.starts_with(home)),
            None => Ok(false),
        }
    };
    let mut out = Look::default();
    let mut folders = vec![base.to_path_buf()];
    for (i, part) in pattern.parts.iter().enumerate() {
        let is_last = i + 1 == pattern.parts.len();
        let mut next = Vec::new();
        for folder in &folders {
            let mut here = Vec::new();
            if let Some(name) = literal(part) {
                // (before anything is asked for it: `\\server\x` would be a
                // call there)
                if inside && is_a_way(&name, cfg!(windows)) {
                    let name = crate::compare_view::sanitize_upto(&name, 100);
                    return Err(crate::tr!(
                        "폴더의 레시피에서는 경로를 /로만 나눔 (\\와 : 는 쓸 수 없음): {name}",
                        "in the recipe of a folder only / divides a path (no \\ or :): {name}"
                    ));
                }
                here.push(folder.join(name));
            } else {
                let part = folded(part);
                for entry in std::fs::read_dir(folder).map_err(|e| failed(folder, e))? {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(crate::session::cancelled_msg().into());
                    }
                    let name = entry.map_err(|e| failed(folder, e))?.file_name();
                    let letters: Vec<char> = rule().fold(&name.to_string_lossy()).chars().collect();
                    if fits(&part, &letters) {
                        here.push(folder.join(name));
                    }
                }
            }
            for path in here {
                if cancel.load(Ordering::Relaxed) {
                    return Err(crate::session::cancelled_msg().into());
                }
                if !is_last {
                    if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                        match leads_out(&path).map_err(|e| failed(&path, e))? {
                            true => out.outside += 1,
                            false => next.push(path),
                        }
                    }
                    continue;
                }
                match std::fs::symlink_metadata(&path) {
                    // (its folder was looked at: whatever else may lead away)
                    Ok(m) if m.is_file() && leads_out(&path).map_err(|e| failed(&path, e))? => {
                        out.outside += 1;
                    }
                    Ok(m) if m.is_file() => out.files.push(Found {
                        path,
                        len: m.len(),
                        modified: m.modified().ok(),
                    }),
                    Ok(_) => out.others += 1,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(failed(&path, e)),
                }
            }
            if out.files.len() > MAX_FILES {
                return Err(crate::tr!(
                    "맞는 파일이 {MAX_FILES}개를 넘음",
                    "more than {MAX_FILES} files fit"
                ));
            }
        }
        folders = next;
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The name of a file as it is shown.
fn shown(f: &Found) -> String {
    let name = f.path.file_name().unwrap_or(f.path.as_os_str());
    crate::compare_view::sanitize(&name.to_string_lossy())
}

impl Look {
    /// The files to send, or why there is nothing to send.
    pub fn chosen(&self, many: bool) -> Result<&[Found], String> {
        const NAMED: usize = 3;
        let n = self.files.len();
        match n {
            0 if self.outside > 0 => Err(t(
                "폴더 밖으로 나가는 링크라 보내지 않음",
                "a link that leads out of the folder: not sent",
            )
            .into()),
            0 if self.others == 0 => Err(t("맞는 파일이 없음", "no file fits").into()),
            0 => Err(crate::tr!(
                "맞는 파일이 없음 (폴더나 링크만 {}개)",
                "no file fits (only folders or links: {})",
                self.others
            )),
            1 => Ok(&self.files),
            _ if many => Ok(&self.files),
            _ => {
                let some: Vec<_> = self.files.iter().take(NAMED).map(shown).collect();
                let more = if n > NAMED { " …" } else { "" };
                let names = crate::compare_view::sanitize_upto(&some.join(", "), 100);
                Err(crate::tr!(
                    "맞는 파일이 {n}개라 하나로 정할 수 없음: {names}{more} (모두 올리려면 many = true)",
                    "{n} files fit, not one: {names}{more} (many = true sends them all)"
                ))
            }
        }
    }
}

/// Whether `now` is what was shown before the run; else what differs.
pub fn same(shown_then: &[Found], now: &[Found]) -> Result<(), String> {
    let [then_all, now_all] = [shown_then, now].map(|all| all.iter().collect::<HashSet<_>>());
    let changed = (shown_then.iter().filter(|f| !now_all.contains(f)))
        .chain(now.iter().filter(|f| !then_all.contains(f)))
        .next();
    match changed {
        None => Ok(()),
        Some(f) => {
            let name = shown(f);
            Err(crate::tr!(
                "미리보기 뒤에 바뀜: {name}",
                "changed since it was shown: {name}"
            ))
        }
    }
}

/// The script that runs `command` on a server with `env`, in the home folder
/// and with nothing to read. It ends when its stdin does, with all that the
/// command started; its last line is `mark` and the exit code (what the
/// command left running on purpose may hold the output open).
///
/// The command gets a process group of its own, to be ended as a whole:
/// `setsid` where there is one (Linux), else the shell's job control, which
/// `dash` has only on a terminal. (Off again at once: with it the shell writes
/// each job that ends, values and all. What it says itself goes nowhere: the
/// `bash` of macOS complains now and then of a group that is there already.)
///
/// What ends the group goes on when the command is gone, and then takes no
/// signal itself: a child that did not listen to the first one is still there.
///
/// `secrets`: names whose values are the first lines of its stdin, one each.
/// Anybody on the server sees a command line; this is not on one.
pub fn remote_script(
    command: &str,
    env: &[(String, OsString)],
    secrets: &Secrets,
    mark: &str,
) -> Vec<u8> {
    let quoted = |b: &[u8]| crate::remote::sh_quote(b);
    let mut s = b"exec 3<&0 4>&1 2>/dev/null; ".to_vec();
    for name in secrets.names() {
        s.extend_from_slice(
            format!("IFS= read -r {name} <&3 || exit 1; export {name}; ").as_bytes(),
        );
    }
    s.extend_from_slice(
        b"if command -v setsid >/dev/null 2>&1; then s=setsid; else s=; set -m; fi; \
( exec $s env",
    );
    for (name, value) in env {
        s.push(b' ');
        s.extend_from_slice(name.as_bytes());
        s.push(b'=');
        s.extend_from_slice(&quoted(value.as_encoded_bytes()));
    }
    // (`-e`: what comes after a failure is not done)
    s.extend_from_slice(b" sh -ec ");
    s.extend_from_slice(&quoted(command.as_bytes()));
    // (`dash` knows `--` only after `-s`, others only the short form)
    let group =
        |sig: &str| format!("{{ kill -s {sig} -- -$p || kill -{sig} -$p || kill -{sig} $p; }}");
    s.extend_from_slice(
        format!(
            " ) </dev/null >&4 2>&4 3<&- 4>&- & p=$!; exec 4>&-; set +m; \
{{ while read -r x <&3; do :; done; trap '' TERM; {}; sleep 2; {}; }} >/dev/null 2>&1 & c=$!; \
wait $p; r=$?; kill $c 2>/dev/null; printf '\\n%s %s\\n' ",
            group("TERM"),
            group("KILL"),
        )
        .as_bytes(),
    );
    s.extend_from_slice(&quoted(mark.as_bytes()));
    s.extend_from_slice(b" $r; exit $r");
    s
}

/// The exit code in the last line of [`remote_script`], if `line` is that.
/// (An empty line goes before it, which is not the command's.)
pub fn end_of(line: &[u8], mark: &str) -> Option<i32> {
    let line = std::str::from_utf8(line.strip_suffix(b"\r").unwrap_or(line)).ok()?;
    let code = line.strip_prefix(mark)?.strip_prefix(' ')?;
    let digits = !code.is_empty() && code.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| code.parse().ok())?
}

/// The command that asks for `url` on a server with what it has, giving up
/// after `limit`; exit [`crate::services::MISSING_CODE`] when it has nothing.
/// Both follow where they are sent.
pub fn url_command(url: &str, limit: Duration) -> String {
    let url = String::from_utf8_lossy(&crate::remote::sh_quote(url.as_bytes())).into_owned();
    let secs = limit.as_secs().max(1);
    let missing = crate::services::MISSING_CODE;
    format!(
        "if command -v curl >/dev/null 2>&1; then \
exec curl -gfsSL --max-redirs 5 --max-time {secs} -o /dev/null {url}; \
elif command -v wget >/dev/null 2>&1; then \
exec wget -q -T {secs} -O /dev/null {url}; \
else echo 'curl/wget: not found' >&2; exit {missing}; fi"
    )
}

#[cfg(test)]
#[path = "recipe_plan_tests.rs"]
mod tests;
