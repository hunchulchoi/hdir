//! Pure classification and security guard helpers for `.env` files.
//!
//! No IO lives here: only filename/path classification (used by preview,
//! viewer, and the upcoming `.env` tool window) and pure safety checks.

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

#[cfg(test)]
mod tests {
    use super::*;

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
