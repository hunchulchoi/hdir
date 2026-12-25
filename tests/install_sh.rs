//! `scripts/install.sh` end to end with `--skip-build`, a fake font archive
//! (a plain tar, so no `xz` is needed) and HOME / XDG dirs pointed into temp
//! dirs. Nothing is downloaded and `fc-cache` is switched off with the
//! test-only `HDIR_INSTALL_TEST_NO_SYSTEM`.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FAMILY: &str = "D2KodingLigature Nerd Font Mono";
const REGULAR: &str = "D2KodingLigatureNerdFontMono-Regular.ttf";
const BOLD: &str = "D2KodingLigatureNerdFontMono-Bold.ttf";

struct Env {
    _root: tempfile::TempDir,
    base: PathBuf,
    /// A copy of the repo's scripts under a path with a space, Korean and a quote.
    repo: PathBuf,
    home: PathBuf,
    archive: PathBuf,
    sha: String,
}

fn env() -> Env {
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path()).unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = base.join("hdir 한글 it's repo");
    fs::create_dir_all(repo.join("scripts")).unwrap();
    fs::create_dir_all(repo.join("shell")).unwrap();
    fs::copy(
        manifest.join("scripts/install.sh"),
        repo.join("scripts/install.sh"),
    )
    .unwrap();
    for f in ["hdir.bash", "hdir.zsh", "hdir.fish"] {
        fs::copy(manifest.join("shell").join(f), repo.join("shell").join(f)).unwrap();
    }
    let home = base.join("홈 dir");
    fs::create_dir(&home).unwrap();
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join(REGULAR), "regular font bytes").unwrap();
    fs::write(src.join(BOLD), "bold font bytes!!").unwrap();
    fs::write(src.join("D2KodingLigatureNerdFont-Regular.ttf"), "other").unwrap();
    let archive = base.join("D2Coding.tar");
    let tar = Command::new("tar")
        .arg("-cf")
        .arg(&archive)
        .arg("-C")
        .arg(&src)
        .args([REGULAR, BOLD, "D2KodingLigatureNerdFont-Regular.ttf"])
        .status()
        .unwrap();
    assert!(tar.success());
    let out = Command::new("sh")
        .arg("-c")
        .arg("sha256sum \"$1\" 2>/dev/null || shasum -a 256 \"$1\"")
        .arg("sh")
        .arg(&archive)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    assert_eq!(sha.len(), 64);
    Env {
        _root: root,
        base,
        repo,
        home,
        archive,
        sha,
    }
}

impl Env {
    fn fonts(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home.join("Library/Fonts")
        } else {
            self.base.join("xdg-data/fonts")
        }
    }
    fn config(&self) -> PathBuf {
        self.base.join("xdg-config/hdir/config.toml")
    }
    fn backups(&self, dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .map(|d| {
                d.map(|e| e.unwrap().path())
                    .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> (bool, String) {
        let mut c = Command::new("sh");
        c.arg(self.repo.join("scripts/install.sh"))
            .args(args)
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", self.base.join("xdg-data"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg-config"))
            .env("SHELL", "/bin/bash")
            // (or the real `.zshrc` of who runs the tests is written)
            .env_remove("ZDOTDIR")
            .env("HDIR_INSTALL_TEST_NO_SYSTEM", "1")
            .env_remove("HDIR_INSTALL_TEST_SHA256")
            .stdin(Stdio::null());
        for (k, v) in extra {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    }

    fn run_yes(&self, more: &[&str]) -> (bool, String) {
        let archive = self.archive.to_string_lossy().into_owned();
        let mut args = vec!["--yes", "--skip-build", "--font-archive", &archive];
        args.extend_from_slice(more);
        self.run(&args, &[("HDIR_INSTALL_TEST_SHA256", &self.sha)])
    }
}

#[test]
fn a_hash_mismatch_installs_nothing() {
    let e = env();
    let archive = e.archive.to_string_lossy().into_owned();
    let wrong = "0".repeat(64);
    let args = [
        "--yes",
        "--skip-build",
        "--font-archive",
        &archive,
        "--no-shell",
    ];
    let (ok, out) = e.run(&args, &[("HDIR_INSTALL_TEST_SHA256", &wrong)]);
    assert!(!ok, "{out}");
    assert!(!e.fonts().exists(), "{out}");
    // without the override the real pinned hash applies, which a fake archive fails
    let (ok, out) = e.run(&args, &[]);
    assert!(!ok && !e.fonts().exists(), "{out}");
    assert!(!e.config().exists());
}

#[test]
fn fonts_are_copied_and_a_rerun_changes_nothing() {
    let e = env();
    let (ok, out) = e.run_yes(&["--no-shell", "--no-terminal-font"]);
    assert!(ok, "{out}");
    assert_eq!(
        fs::read_to_string(e.fonts().join(REGULAR)).unwrap(),
        "regular font bytes"
    );
    assert_eq!(
        fs::read_to_string(e.fonts().join(BOLD)).unwrap(),
        "bold font bytes!!"
    );
    assert_eq!(
        fs::read_dir(e.fonts()).unwrap().count(),
        2,
        "only Mono Regular and Bold"
    );
    let before = fs::metadata(e.fonts().join(REGULAR))
        .unwrap()
        .modified()
        .unwrap();
    let (ok, out) = e.run_yes(&["--no-shell", "--no-terminal-font"]);
    assert!(ok && out.contains("already installed"), "{out}");
    let after = fs::metadata(e.fonts().join(REGULAR))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before, after);
}

#[test]
fn terminal_font_help_names_the_family_and_edits_no_terminal_config() {
    let e = env();
    let (ok, out) = e.run_yes(&["--no-shell"]);
    assert!(
        ok && out.contains(FAMILY) && out.contains("Terminal.app"),
        "{out}"
    );
    assert!(
        out.contains("GNOME Terminal") && out.contains("iTerm2"),
        "{out}"
    );
}

#[test]
fn config_toml_gets_icons_once_keeping_other_content() {
    let e = env();
    let flags = ["--no-shell", "--no-terminal-font", "--icons-nerd"];
    // created when missing
    let (ok, out) = e.run_yes(&flags);
    assert!(ok, "{out}");
    assert_eq!(
        fs::read_to_string(e.config()).unwrap(),
        "icons = \"nerd\"\n"
    );
    // existing content: inserted at top level, before the first table
    fs::write(
        e.config(),
        "theme = \"mdir\"\n\n[servers.x]\nhost = \"h\"\n# icons = \"none\"\n",
    )
    .unwrap();
    let (ok, out) = e.run_yes(&flags);
    assert!(ok, "{out}");
    let text = fs::read_to_string(e.config()).unwrap();
    assert_eq!(
        text,
        "theme = \"mdir\"\n\nicons = \"nerd\"\n\n[servers.x]\nhost = \"h\"\n# icons = \"none\"\n"
    );
    let parsed: toml::Table = text.parse().unwrap();
    assert_eq!(parsed["icons"].as_str(), Some("nerd"));
    // a rerun duplicates nothing
    let (ok, out) = e.run_yes(&flags);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.config()).unwrap(), text);
    // no trailing newline, no tables: appended
    fs::write(e.config(), "theme = \"mdir\"").unwrap();
    let (ok, out) = e.run_yes(&flags);
    assert!(ok, "{out}");
    assert_eq!(
        fs::read_to_string(e.config()).unwrap(),
        "theme = \"mdir\"\nicons = \"nerd\"\n"
    );
}

#[test]
fn an_existing_icons_line_is_not_replaced_without_asking() {
    let e = env();
    fs::create_dir_all(e.config().parent().unwrap()).unwrap();
    let original = "icons = \"none\" # off\n[x]\ny = 1\n";
    fs::write(e.config(), original).unwrap();
    // --yes takes the default for the replace question, which is no
    let (ok, out) = e.run_yes(&["--no-shell", "--no-terminal-font", "--icons-nerd"]);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.config()).unwrap(), original);
}

#[test]
fn bashrc_line_is_added_once_and_quoted_for_odd_paths() {
    let e = env();
    // macOS login shells read .bash_profile, not .bashrc
    let rc_name = if cfg!(target_os = "macos") {
        ".bash_profile"
    } else {
        ".bashrc"
    };
    let rc = e.home.join(rc_name);
    fs::write(&rc, "alias ll='ls -l'").unwrap(); // no trailing newline
    for _ in 0..2 {
        let (ok, out) = e.run_yes(&["--no-font"]);
        assert!(ok, "{out}");
    }
    let text = fs::read_to_string(&rc).unwrap();
    assert!(
        text.starts_with("alias ll='ls -l'\n# hdir shell integration\n"),
        "{text}"
    );
    assert_eq!(
        text.matches("hdir.bash").count(),
        1,
        "added exactly once: {text}"
    );
    assert_eq!(
        e.backups(&e.home, &format!("{rc_name}.hdir-backup-")).len(),
        1
    );
    // the line really loads the wrapper, spaces, Korean and the quote included
    let out = Command::new("bash")
        .env("HOME", &e.home)
        .env_remove("BASH_ENV")
        .arg("-c")
        .arg(format!(
            ". '{}'; declare -F h",
            rc.to_string_lossy().replace('\'', "'\\''")
        ))
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert!(
        so.trim() == "h", // declare -F prints the name whatever the locale
        "{so} {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn fish_and_zsh_get_their_own_file_and_quoting() {
    let e = env();
    let (ok, out) = e.run(
        &["--yes", "--skip-build", "--no-font"],
        &[("SHELL", "/usr/bin/fish")],
    );
    assert!(ok, "{out}");
    let cfg = fs::read_to_string(e.base.join("xdg-config/fish/config.fish")).unwrap();
    let script = e.repo.join("shell/hdir.fish");
    let want = format!(
        "source '{}'",
        script
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
    );
    assert!(cfg.contains(&want), "{cfg}");
    let (ok, out) = e.run(
        &["--yes", "--skip-build", "--no-font"],
        &[("SHELL", "/bin/zsh")],
    );
    assert!(ok, "{out}");
    let zshrc = fs::read_to_string(e.home.join(".zshrc")).unwrap();
    assert!(zshrc.contains("hdir.zsh'"), "{zshrc}");
    // an unknown shell is only told about, nothing is written
    let (ok, out) = e.run(
        &["--yes", "--skip-build", "--no-font"],
        &[("SHELL", "/bin/tcsh")],
    );
    assert!(ok && out.contains("tcsh"), "{out}");
}

#[test]
fn without_yes_and_without_a_terminal_optional_steps_are_skipped() {
    let e = env();
    let archive = e.archive.to_string_lossy().into_owned();
    let (ok, out) = e.run(
        &["--skip-build", "--font-archive", &archive],
        &[("HDIR_INSTALL_TEST_SHA256", &e.sha)],
    );
    assert!(ok, "{out}");
    assert!(!e.fonts().exists() && !e.config().exists());
    assert!(!e.home.join(".bashrc").exists() && !e.home.join(".bash_profile").exists());
}

#[test]
fn the_build_step_runs_cargo_install_on_the_repo_root_locked() {
    let e = env();
    let bin = e.base.join("fakebin");
    fs::create_dir(&bin).unwrap();
    let log = e.base.join("cargo.log");
    let cargo = bin.join("cargo");
    common::write_script(
        &cargo,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$CARGO_LOG\"\n",
    );
    let (ok, out) = e.run(
        &["--yes", "--no-font", "--no-shell"],
        &[
            ("HDIR_INSTALL_TEST_CARGO", &cargo.to_string_lossy()),
            ("CARGO_LOG", &log.to_string_lossy()),
        ],
    );
    assert!(ok, "{out}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!("install\n--path\n{}\n--locked\n", e.repo.display())
    );
}

#[test]
fn zsh_honours_zdotdir() {
    let e = env();
    let zdot = e.base.join("zdot 한글");
    fs::create_dir(&zdot).unwrap();
    let (ok, out) = e.run(
        &["--yes", "--skip-build", "--no-font"],
        &[("SHELL", "/bin/zsh"), ("ZDOTDIR", &zdot.to_string_lossy())],
    );
    assert!(ok, "{out}");
    assert!(
        fs::read_to_string(zdot.join(".zshrc"))
            .unwrap()
            .contains("hdir.zsh'")
    );
    assert!(!e.home.join(".zshrc").exists());
}

#[test]
fn a_config_that_cannot_be_written_is_left_intact_and_fails() {
    use std::os::unix::fs::PermissionsExt;
    let e = env();
    let dir = e.config().parent().unwrap().to_path_buf();
    fs::create_dir_all(&dir).unwrap();
    let original = "theme = \"mdir\"\n";
    fs::write(e.config(), original).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let writable_anyway = fs::write(dir.join("probe"), "x").is_ok(); // root
    let (ok, out) = e.run_yes(&["--no-shell", "--no-terminal-font", "--icons-nerd"]);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    if writable_anyway {
        eprintln!("skipped: directory permissions are not enforced here");
        return;
    }
    assert!(!ok, "{out}");
    assert_eq!(fs::read_to_string(e.config()).unwrap(), original);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no stray temp file");
}

/// Source the script (functions only) and run `code`.
fn sourced(e: &Env, code: &str, extra: &[(&str, &str)]) -> String {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(format!(". \"$1\"; {code}"))
        .arg("sh")
        .arg(e.repo.join("scripts/install.sh"))
        .env("HOME", &e.home)
        .env_remove("ZDOTDIR")
        .env("HDIR_INSTALL_SOURCE_ONLY", "1");
    for (k, v) in extra {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn the_test_hash_override_needs_a_local_archive_and_warns() {
    let e = env();
    let pinned = "acdc66f5df6e64a7e1d41f89930b163da5345cf45f7dd08e41a98da255002c95";
    let over = [("HDIR_INSTALL_TEST_SHA256", "abcdef")];
    let without = sourced(&e, "FONT_ARCHIVE=; expected_sha256 tar", &over);
    assert!(
        without.contains(pinned) && !without.contains("abcdef"),
        "{without}"
    );
    assert!(
        without.contains("HDIR_INSTALL_TEST_SHA256"),
        "ignored with a warning: {without}"
    );
    let with = sourced(&e, "FONT_ARCHIVE=/x.tar; expected_sha256 tar", &over);
    assert!(with.contains("abcdef"), "{with}");
    assert!(
        with.contains("HDIR_INSTALL_TEST_SHA256"),
        "a warning: {with}"
    );
}

#[test]
fn source_only_mode_says_that_it_does_nothing() {
    let e = env();
    let out = sourced(&e, "true", &[]);
    assert!(out.contains("HDIR_INSTALL_SOURCE_ONLY"), "{out}");
}

#[test]
fn macos_bash_uses_the_first_existing_login_file_else_bash_profile() {
    let e = env();
    // pretend to be macOS
    let pick = |e: &Env| {
        sourced(
            e,
            "uname() { echo Darwin; }; rc_for bash",
            &[("HOME", &e.home.to_string_lossy())],
        )
        .lines()
        .find(|l| l.starts_with('/'))
        .unwrap_or_default()
        .to_string()
    };
    let home = e.home.to_string_lossy().into_owned();
    assert_eq!(pick(&e), format!("{home}/.bash_profile"), "nothing exists");
    fs::write(e.home.join(".profile"), "# p\n").unwrap();
    assert_eq!(pick(&e), format!("{home}/.profile"));
    fs::write(e.home.join(".bash_login"), "# l\n").unwrap();
    assert_eq!(
        pick(&e),
        format!("{home}/.bash_login"),
        "login before profile"
    );
    fs::write(e.home.join(".bash_profile"), "# b\n").unwrap();
    assert_eq!(pick(&e), format!("{home}/.bash_profile"));
}

#[test]
fn a_symlinked_config_stays_a_link_and_the_target_is_edited() {
    let e = env();
    let target_dir = e.base.join("dotfiles");
    fs::create_dir(&target_dir).unwrap();
    let target = target_dir.join("config.toml");
    fs::write(&target, "theme = \"mdir\"\n").unwrap();
    fs::create_dir_all(e.config().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, e.config()).unwrap();
    let (ok, out) = e.run_yes(&["--no-shell", "--no-terminal-font", "--icons-nerd"]);
    assert!(ok, "{out}");
    assert!(
        fs::symlink_metadata(e.config())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        "theme = \"mdir\"\nicons = \"nerd\"\n"
    );
}

#[test]
fn under_the_test_switch_the_build_step_needs_skip_build_or_a_test_cargo() {
    let e = env();
    let bin = e.base.join("fakebin");
    fs::create_dir(&bin).unwrap();
    let log = e.base.join("cargo.log");
    let cargo = bin.join("cargo");
    common::write_script(&cargo, "#!/bin/sh\necho ran > \"$CARGO_LOG\"\n");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let (ok, out) = e.run(
        &["--yes", "--no-font", "--no-shell"],
        &[("PATH", &path), ("CARGO_LOG", &log.to_string_lossy())],
    );
    assert!(!ok && out.contains("--skip-build"), "{out}");
    assert!(!log.exists(), "cargo must not run");
}
