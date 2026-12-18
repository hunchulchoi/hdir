#![cfg(windows)]
//! `scripts/install.ps1` end to end with `-SkipBuild`, a fake font archive and
//! every target (LOCALAPPDATA, APPDATA, profile) pointed into temp dirs. The
//! registry and font registration are switched off with the test-only
//! `HDIR_INSTALL_TEST_NO_SYSTEM`; nothing is downloaded. Needs `pwsh`; a
//! missing pwsh fails on Windows and skips elsewhere (like `shell_pwsh`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FAMILY: &str = "D2KodingLigature Nerd Font Mono";
const REGULAR: &str = "D2KodingLigatureNerdFontMono-Regular.ttf";
const BOLD: &str = "D2KodingLigatureNerdFontMono-Bold.ttf";

fn pwsh() -> bool {
    let ok = Command::new("pwsh")
        .args(["-NoProfile", "-Command", "exit 0"])
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(ok || !cfg!(windows), "pwsh must run on Windows");
    ok
}

struct Env {
    _root: tempfile::TempDir,
    base: PathBuf,
    /// A copy of the repo's scripts under a path with a space and Korean.
    repo: PathBuf,
    local: PathBuf,
    appdata: PathBuf,
    archive: PathBuf,
    sha: String,
}

fn plain(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))
}

fn env() -> Env {
    let root = tempfile::tempdir().unwrap();
    let base = plain(&fs::canonicalize(root.path()).unwrap());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = base.join("hdir 한글 repo");
    fs::create_dir_all(repo.join("scripts")).unwrap();
    fs::create_dir_all(repo.join("shell")).unwrap();
    fs::copy(
        manifest.join("scripts/install.ps1"),
        repo.join("scripts/install.ps1"),
    )
    .unwrap();
    fs::copy(manifest.join("shell/hdir.ps1"), repo.join("shell/hdir.ps1")).unwrap();
    let (local, appdata) = (base.join("local"), base.join("appdata"));
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(&appdata).unwrap();
    // a flat zip with the two fonts (plus one that must not be installed)
    let src = base.join("zipsrc");
    fs::create_dir(&src).unwrap();
    fs::write(src.join(REGULAR), "regular font bytes").unwrap();
    fs::write(src.join(BOLD), "bold font bytes!!").unwrap();
    fs::write(src.join("D2KodingLigatureNerdFont-Regular.ttf"), "other").unwrap();
    let archive = base.join("D2Coding.zip");
    let out = Command::new("pwsh")
        .args([
            "-NoProfile",
            "-Command",
            "Compress-Archive -Path \"$env:ZSRC\\*\" -DestinationPath $env:ZDST; \
             (Get-FileHash -LiteralPath $env:ZDST -Algorithm SHA256).Hash.ToLower()",
        ])
        .env("ZSRC", &src)
        .env("ZDST", &archive)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(sha.len(), 64, "{sha}");
    Env {
        _root: root,
        repo,
        local,
        appdata,
        archive,
        sha,
        base,
    }
}

impl Env {
    fn fonts(&self) -> PathBuf {
        self.local.join(r"Microsoft\Windows\Fonts")
    }
    fn wt(&self) -> PathBuf {
        self.local.join(r"Microsoft\Windows Terminal\settings.json")
    }
    fn config(&self) -> PathBuf {
        self.appdata.join(r"hdir\config.toml")
    }
    fn profile(&self) -> PathBuf {
        self.base.join("프로필 dir").join("it's profile.ps1")
    }
    fn write_wt(&self, text: &str) {
        fs::create_dir_all(self.wt().parent().unwrap()).unwrap();
        fs::write(self.wt(), text).unwrap();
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

    /// Run the script; `extra` env pairs. Returns (success, stdout).
    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> (bool, String) {
        let mut c = Command::new("pwsh");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(self.repo.join("scripts/install.ps1"))
            .args(args)
            .env("LOCALAPPDATA", &self.local)
            .env("APPDATA", &self.appdata)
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

    /// `-Yes -SkipBuild` plus the fake archive and its hash.
    fn run_yes(&self, more: &[&str]) -> (bool, String) {
        let archive = self.archive.to_string_lossy().into_owned();
        let mut args = vec!["-Yes", "-SkipBuild", "-FontArchive", &archive];
        args.extend_from_slice(more);
        self.run(&args, &[("HDIR_INSTALL_TEST_SHA256", &self.sha)])
    }
}

macro_rules! need_pwsh {
    () => {
        if !pwsh() {
            eprintln!("skipped: no pwsh");
            return;
        }
    };
}

#[test]
fn a_hash_mismatch_installs_nothing() {
    need_pwsh!();
    let e = env();
    e.write_wt("{ \"profiles\": { \"defaults\": {} } }");
    let archive = e.archive.to_string_lossy().into_owned();
    // the override says something else
    let wrong = "0".repeat(64);
    let (ok, out) = e.run(
        &["-Yes", "-SkipBuild", "-FontArchive", &archive, "-NoShell"],
        &[("HDIR_INSTALL_TEST_SHA256", &wrong)],
    );
    assert!(!ok, "{out}");
    assert!(!e.fonts().exists(), "{out}");
    assert_eq!(
        fs::read_to_string(e.wt()).unwrap(),
        "{ \"profiles\": { \"defaults\": {} } }",
        "terminal settings untouched"
    );
    // without the override the real pinned hash applies, which a fake archive fails
    let (ok, out) = e.run(
        &["-Yes", "-SkipBuild", "-FontArchive", &archive, "-NoShell"],
        &[],
    );
    assert!(!ok && !e.fonts().exists(), "{out}");
}

#[test]
fn fonts_are_copied_and_a_rerun_changes_nothing() {
    need_pwsh!();
    let e = env();
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont"]);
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
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont"]);
    assert!(ok && out.contains("already installed"), "{out}");
    let after = fs::metadata(e.fonts().join(REGULAR))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before, after);
}

#[test]
fn terminal_font_is_set_in_empty_defaults_keeping_comments() {
    need_pwsh!();
    let e = env();
    let original = "{\n  // keep me\n  \"theme\": \"dark\", /* and me */\n  \"profiles\": {\n    \"defaults\": {},\n    \"list\": [ { \"name\": \"한글\", }, ],\n  },\n}\n";
    e.write_wt(original);
    let (ok, out) = e.run_yes(&["-NoShell"]);
    assert!(ok, "{out}");
    let new = fs::read_to_string(e.wt()).unwrap();
    assert!(new.contains("// keep me") && new.contains("/* and me */"));
    assert!(new.contains("\"list\": [ { \"name\": \"한글\", }, ],"));
    assert_eq!(
        hdir::nerdfont::wt_font_faces(&new, None),
        Some(vec![FAMILY.to_string()]),
        "{new}"
    );
    let dir = e.wt().parent().unwrap().to_path_buf();
    let backups = e.backups(&dir, "settings.json.hdir-backup-");
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), original);
    // a second run sees the font and changes nothing
    let (ok, out) = e.run_yes(&["-NoShell"]);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.wt()).unwrap(), new);
    assert_eq!(e.backups(&dir, "settings.json.hdir-backup-").len(), 1);
}

#[test]
fn terminal_font_is_added_to_defaults_that_have_other_keys() {
    need_pwsh!();
    let e = env();
    e.write_wt(
        "{\n  \"profiles\": {\n    \"defaults\": {\n      \"colorScheme\": \"One Half Dark\"\n    }\n  }\n}\n",
    );
    let (ok, out) = e.run_yes(&["-NoShell"]);
    assert!(ok, "{out}");
    let new = fs::read_to_string(e.wt()).unwrap();
    assert!(new.contains("\"colorScheme\": \"One Half Dark\""), "{new}");
    assert_eq!(
        hdir::nerdfont::wt_font_faces(&new, None),
        Some(vec![FAMILY.to_string()]),
        "{new}"
    );
}

#[test]
fn defaults_with_a_font_are_left_alone_with_manual_steps() {
    need_pwsh!();
    let e = env();
    let original =
        "{\n  \"profiles\": { \"defaults\": { \"font\": { \"face\": \"Consolas\" } } }\n}\n";
    e.write_wt(original);
    let (ok, out) = e.run_yes(&["-NoShell"]);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.wt()).unwrap(), original);
    assert!(
        e.backups(e.wt().parent().unwrap(), "settings.json.hdir-backup-")
            .is_empty()
    );
    assert!(
        out.contains(FAMILY) && out.contains("profiles.defaults"),
        "{out}"
    );
}

#[test]
fn config_toml_gets_icons_once_keeping_other_content() {
    need_pwsh!();
    let e = env();
    // created when missing
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont", "-IconsNerd"]);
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
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont", "-IconsNerd"]);
    assert!(ok, "{out}");
    let text = fs::read_to_string(e.config()).unwrap();
    assert_eq!(
        text,
        "theme = \"mdir\"\n\nicons = \"nerd\"\n\n[servers.x]\nhost = \"h\"\n# icons = \"none\"\n"
    );
    let parsed: toml::Table = text.parse().unwrap();
    assert_eq!(parsed["icons"].as_str(), Some("nerd"));
    // a rerun duplicates nothing
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont", "-IconsNerd"]);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.config()).unwrap(), text);
}

#[test]
fn an_existing_icons_line_is_not_replaced_without_asking() {
    need_pwsh!();
    let e = env();
    fs::create_dir_all(e.config().parent().unwrap()).unwrap();
    let original = "icons = \"none\" # off\n[x]\ny = 1\n";
    fs::write(e.config(), original).unwrap();
    // -Yes takes the default for the replace question, which is no
    let (ok, out) = e.run_yes(&["-NoShell", "-NoTerminalFont", "-IconsNerd"]);
    assert!(ok, "{out}");
    assert_eq!(fs::read_to_string(e.config()).unwrap(), original);
}

#[test]
fn profile_line_is_added_once_and_quoted_for_odd_paths() {
    need_pwsh!();
    let e = env();
    let profile = e.profile();
    let p = profile.to_string_lossy().into_owned();
    // an existing profile is kept and backed up
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    fs::write(&profile, "Set-Alias ll Get-ChildItem").unwrap();
    for _ in 0..2 {
        let (ok, out) = e.run_yes(&["-NoFont", "-ProfilePath", &p]);
        assert!(ok, "{out}");
    }
    let text = fs::read_to_string(&profile).unwrap();
    assert!(text.starts_with("Set-Alias ll Get-ChildItem"), "{text}");
    let script = e.repo.join("shell").join("hdir.ps1");
    assert_eq!(
        text.matches(&*script.to_string_lossy()).count(),
        1,
        "added exactly once: {text}"
    );
    assert_eq!(
        e.backups(profile.parent().unwrap(), "it's profile.ps1.hdir-backup-")
            .len(),
        1
    );
    // the line really loads the wrapper, spaces and Korean included
    let out = Command::new("pwsh")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(format!(
            ". '{}'; if (Get-Command h -CommandType Function -ErrorAction SilentlyContinue) {{ 'LOADED' }}",
            p.replace('\'', "''")
        ))
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    assert!(
        so.contains("LOADED"),
        "{so} {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_new_profile_is_created_with_a_bom() {
    need_pwsh!();
    let e = env();
    let profile = e.profile();
    let (ok, out) = e.run_yes(&["-NoFont", "-ProfilePath", &profile.to_string_lossy()]);
    assert!(ok, "{out}");
    let bytes = fs::read(&profile).unwrap();
    assert_eq!(
        &bytes[..3],
        b"\xEF\xBB\xBF",
        "5.1 needs a BOM for Korean paths"
    );
}

#[test]
fn without_yes_and_without_a_terminal_optional_steps_are_skipped() {
    need_pwsh!();
    let e = env();
    e.write_wt("{ \"profiles\": { \"defaults\": {} } }");
    let profile = e.profile();
    let archive = e.archive.to_string_lossy().into_owned();
    let (ok, out) = e.run(
        &[
            "-SkipBuild",
            "-FontArchive",
            &archive,
            "-ProfilePath",
            &profile.to_string_lossy(),
        ],
        &[("HDIR_INSTALL_TEST_SHA256", &e.sha)],
    );
    assert!(ok, "{out}");
    assert!(!e.fonts().exists() && !profile.exists() && !e.config().exists());
    assert_eq!(
        fs::read_to_string(e.wt()).unwrap(),
        "{ \"profiles\": { \"defaults\": {} } }"
    );
}

#[test]
fn the_build_step_runs_cargo_install_on_the_repo_root_locked() {
    need_pwsh!();
    let e = env();
    let bin = e.base.join("fakebin");
    fs::create_dir(&bin).unwrap();
    let log = e.base.join("cargo.log");
    fs::write(bin.join("cargo.cmd"), "@echo %*> \"%CARGO_LOG%\"\r\n").unwrap();
    let path = format!(
        "{};{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let (ok, out) = e.run(
        &["-Yes", "-NoFont", "-NoShell"],
        &[("PATH", &path), ("CARGO_LOG", &log.to_string_lossy())],
    );
    assert!(ok, "{out}");
    // the repo path is Korean and cmd writes the OEM code page: read lossily
    let logged = String::from_utf8_lossy(&fs::read(&log).unwrap()).into_owned();
    assert!(
        logged.trim_start().starts_with("install --path"),
        "{logged}"
    );
    assert!(logged.trim_end().ends_with("--locked"), "{logged}");
}
