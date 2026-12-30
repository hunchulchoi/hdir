//! Pure classification and security guard helpers for `.env` files.
//!
//! No IO lives here: only filename/path classification (used by preview,
//! viewer, and the upcoming `.env` tool window) and pure safety checks.

use std::ffi::OsStr;
use std::path::Path;

/// Suffixes that mark a non-secret template/schema file rather than a live
/// `.env` holding credentials.
const TEMPLATE_SUFFIXES: [&str; 6] = [
    "example", "sample", "template", "dist", "schema", "defaults",
];

/// Whether `name` (a file basename, case-insensitive) is a `.env` file whose
/// values should be treated as secrets and masked by default.
///
/// Matches `.env`, `.envrc`, `.env.*`, and `*.env`, while excluding template
/// files whose final suffix (or stem suffix before `.env`) is in
/// [`TEMPLATE_SUFFIXES`] (e.g. `.env.example`, `.env.local.example`,
/// `.env.sample`, `example.env`, `app.template.env`).
///
/// Fails closed on ambiguous names like `.env.` or `.env.example.local`.
fn is_template_token(tok: &str) -> bool {
    TEMPLATE_SUFFIXES.contains(&tok)
}

/// Whether `name` is any `.env*` / `*.env` / `.envrc` file (both secret files
/// and template files like `.env.example`), used by the `.env` tool window to
/// discover files in a folder.
pub fn is_env_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env" || lower == ".envrc" || lower.starts_with(".env.") || lower.ends_with(".env")
}

/// Whether the `.env` tool window lists `name` of the folder `dir`: a file of
/// that kind, or a link to one (a folder named `.env` is a Python
/// environment), and not the half written file of a save.
pub fn is_env_file(dir: &Path, name: &OsStr) -> bool {
    let text = name.to_string_lossy();
    is_env_filename(&text)
        && !text.starts_with(".hdir-tmp-")
        && std::fs::metadata(crate::platform::join_exact(dir, name)).is_ok_and(|m| m.is_file())
}

pub fn is_secret_env_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == ".env" || lower == ".envrc" {
        return true;
    }
    if let Some(rest) = lower.strip_prefix(".env.") {
        if rest.is_empty() {
            return true;
        }
        return !rest.rsplit('.').next().is_some_and(is_template_token);
    }
    if let Some(stem) = lower.strip_suffix(".env") {
        if stem.is_empty() {
            return true;
        }
        return !stem.rsplit('.').next().is_some_and(is_template_token);
    }
    false
}

/// [`is_secret_env_name`] on the final component of `path` (works for local,
/// remote SSH, and archive paths such as `bundle.zip/sub/.env`).
pub fn is_secret_env_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    is_secret_env_name(&name.to_string_lossy())
}

/// Like [`is_secret_env_path`], and also checks the canonicalized target of a
/// local symlink (for example `app.conf -> .env`).
///
/// Performs filesystem I/O, so call only from worker threads (never on the UI
/// thread) and only for local paths.
pub fn is_secret_env_resolved(path: &Path) -> bool {
    if is_secret_env_path(path) {
        return true;
    }
    // one look for the many files that are no link (a folder on the way that
    // is one does not change the name)
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return false;
    }
    std::fs::canonicalize(path)
        .ok()
        .is_some_and(|real| is_secret_env_path(&real))
}

/// The `.gitignore` rule for exactly the file `rel` (from the folder of that
/// `.gitignore`): anchored there, with all that a rule reads otherwise
/// escaped. `None` for a name that no line can hold.
pub fn ignore_rule(rel: &Path) -> Option<String> {
    let mut rule = String::new();
    for part in rel.components() {
        let name = part.as_os_str().to_str()?;
        if name.contains(['\n', '\r']) {
            return None;
        }
        let first = rule.is_empty();
        rule.push('/');
        for (i, c) in name.chars().enumerate() {
            if matches!(c, '\\' | '*' | '?' | '[') || (first && i == 0 && matches!(c, '!' | '#')) {
                rule.push('\\');
            }
            rule.push(c);
        }
    }
    // git drops the spaces at the end of a line unless each is escaped
    let body = rule.trim_end_matches(' ').len();
    let spaces = rule.len() - body;
    rule.truncate(body);
    rule.push_str(&"\\ ".repeat(spaces));
    (!rule.is_empty()).then_some(rule)
}

/// Said where [`ignore_rule`] has none.
pub fn no_ignore_rule() -> String {
    crate::i18n::t(
        "줄바꿈이 있거나 UTF-8이 아닌 이름은 .gitignore에 적을 수 없음",
        "A name with a line break or not UTF-8 cannot be written in .gitignore",
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ignore_rule_is_anchored_and_escaped() {
        for (rel, rule) in [
            (".env", "/.env"),
            ("a/b/.env", "/a/b/.env"),
            ("a*b?[c].env", r"/a\*b\?\[c].env"),
            ("!x.env", r"/\!x.env"),
            ("#x.env", r"/\#x.env"),
            ("x.env  ", r"/x.env\ \ "),
            ("내 설정/it's \"q\".env", "/내 설정/it's \"q\".env"),
        ] {
            assert_eq!(
                ignore_rule(Path::new(rel)).as_deref(),
                Some(rule),
                "{rel:?}"
            );
        }
        #[cfg(unix)]
        assert_eq!(
            ignore_rule(Path::new(r"a\b.env")).as_deref(),
            Some(r"/a\\b.env")
        );
    }

    #[test]
    fn a_name_no_line_can_hold_has_no_ignore_rule() {
        for rel in ["a\nb.env", "a\rb.env", "d\n/.env", ""] {
            assert_eq!(ignore_rule(Path::new(rel)), None, "{rel:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::OsStr::from_bytes(b"\xff.env");
            assert_eq!(ignore_rule(Path::new(name)), None);
        }
    }

    /// git itself says what each rule hides.
    #[cfg(unix)]
    #[test]
    fn git_hides_each_escaped_name_and_no_other() {
        let Some(repo) = crate::git_run::testrepo::repo() else {
            return;
        };
        let hidden = |name: &str| {
            let done = std::process::Command::new("git")
                .envs(crate::gitstat::testgit::alone())
                .arg("-C")
                .arg(repo.path())
                .args(["check-ignore", "-q", "--no-index", "--", name])
                .status()
                .unwrap();
            match done.code() {
                Some(0) => true,
                Some(1) => false,
                other => panic!("check-ignore {name:?}: {other:?}"),
            }
        };
        // each with a name that the unescaped or unanchored line would hide
        for (name, other) in [
            (".env", "sub/.env"),
            ("a*b.env", "aXb.env"),
            ("q?.env", "qX.env"),
            ("[x].env", "x.env"),
            ("!bang.env", "bang.env"),
            ("#hash.env", "hash.env"),
            ("tail.env ", "tail.env"),
            (r"back\slash.env", "backslash.env"),
            ("공백 이름's.env", "sub/공백 이름's.env"),
        ] {
            let rule = ignore_rule(Path::new(name)).unwrap();
            crate::git_run::testrepo::write(repo.path(), ".gitignore", &format!("{rule}\n"));
            assert!(hidden(name), "{name:?} by {rule:?}");
            assert!(!hidden(other), "{other:?} by {rule:?}");
        }
    }

    #[test]
    fn detects_secret_env_names_case_insensitively() {
        for name in [
            ".env",
            ".ENV",
            ".envrc",
            ".ENVRC",
            ".env.local",
            ".env.production",
            ".env.prod",
            ".env.staging",
            ".env.development",
            ".env.test",
            ".env.secret",
            ".env.bak",
            ".env.",
            ".env.example.local",
            ".ENV.LOCAL",
            "prod.env",
            "db.env",
            "docker.ENV",
            "staging.local.env",
        ] {
            assert!(is_secret_env_name(name), "should mask: {name}");
        }
    }

    #[test]
    fn excludes_template_and_unrelated_names() {
        for name in [
            ".env.example",
            ".env.EXAMPLE",
            ".env.sample",
            ".env.template",
            ".env.dist",
            ".env.schema",
            ".env.defaults",
            ".env.local.example",
            ".env.prod.template",
            "example.env",
            "sample.env",
            "app.example.env",
            "app.template.env",
            "env",
            "env.txt",
            "env.rs",
            "dotenv.toml",
            "README.md",
            "",
        ] {
            assert!(!is_secret_env_name(name), "should NOT mask: {name}");
        }
    }

    #[test]
    fn path_helper_handles_local_remote_and_archive_paths() {
        assert!(is_secret_env_path(Path::new("/srv/app/.env")));
        assert!(is_secret_env_path(Path::new("/srv/app/.env.production")));
        assert!(is_secret_env_path(Path::new("release.tar.gz/app/.env")));
        assert!(!is_secret_env_path(Path::new("/srv/app/.env.example")));
        assert!(!is_secret_env_path(Path::new("/")));
    }
}
