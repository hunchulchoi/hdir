//! The shell wrappers (`shell/hdir.*`) against a fake `hdir` that writes a
//! chosen directory into the `--cwd-file`.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE_HDIR: &str = r#"#!/bin/sh
# usage: hdir --cwd-file FILE [args...]
[ "$1" = "--cwd-file" ] || exit 64
file=$2
shift 2
for a in "$@"; do printf '%s\0' "$a"; done > "$FAKE_ARGS"
if [ -n "${FAKE_DIR+x}" ]; then printf '%s' "$FAKE_DIR" > "$file"; fi
exit "${FAKE_RC:-0}"
"#;

struct Env {
    _root: tempfile::TempDir,
    bin: PathBuf,
    tmp: PathBuf,
    start: PathBuf,
    args: PathBuf,
}

fn env() -> Env {
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path()).unwrap();
    let (bin, tmp, start) = (base.join("bin"), base.join("tmp"), base.join("start"));
    for d in [&bin, &tmp, &start] {
        fs::create_dir(d).unwrap();
    }
    let fake = bin.join("hdir");
    common::write_script(&fake, FAKE_HDIR);
    Env {
        args: base.join("args"),
        _root: root,
        bin,
        tmp,
        start,
    }
}

fn script(shell: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("shell/hdir.{shell}"))
}

fn available(shell: &str) -> bool {
    Command::new(shell)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `shell` without the startup files of whoever runs the tests: a `.zshenv`
/// that puts a folder with a real `hdir` first in `PATH` would hide the fake.
/// (fish is kept away from its own by `XDG_CONFIG_HOME`.)
fn shell_command(shell: &str) -> Command {
    let mut c = Command::new(shell);
    c.env("ZDOTDIR", "/nonexistent").env_remove("BASH_ENV");
    c
}

/// Source the wrapper, call `h` with `args`, then print `rc=<status>` and `pwd`.
fn run(e: &Env, shell: &str, fake_dir: Option<&str>, rc: i32, args: &str) -> (String, String) {
    let src = script(shell);
    let code = match shell {
        "fish" => format!(
            "source '{}'; h {args}; echo rc=$status; printf '%s' $PWD",
            src.display()
        ),
        _ => format!(
            "source '{}'; h {args}; echo rc=$?; printf '%s' \"$PWD\"",
            src.display()
        ),
    };
    let path = format!(
        "{}:{}",
        e.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut c = shell_command(shell);
    c.args(["-c", &code])
        .current_dir(&e.start)
        .env("PATH", path)
        .env("TMPDIR", &e.tmp)
        // the wrapper loads the aliases of the config folder: not the real one
        .env("XDG_CONFIG_HOME", e.start.parent().unwrap().join("no-xdg"))
        .env("FAKE_ARGS", &e.args)
        .env("FAKE_RC", rc.to_string())
        .env_remove("FAKE_DIR");
    if let Some(d) = fake_dir {
        c.env("FAKE_DIR", d);
    }
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{shell}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let (rc, pwd) = text.split_once('\n').unwrap_or((&text, ""));
    (rc.to_string(), pwd.to_string())
}

fn shells() -> Vec<&'static str> {
    ["bash", "zsh", "fish"]
        .into_iter()
        .filter(|s| script(s).exists() || *s != "fish")
        .filter(|s| available(s))
        .collect()
}

fn leftovers(e: &Env) -> usize {
    fs::read_dir(&e.tmp).unwrap().count()
}

#[test]
fn at_least_bash_is_tested() {
    assert!(shells().contains(&"bash"), "bash is required for this test");
}

#[test]
fn h_changes_to_the_directory_written_by_hdir() {
    for sh in shells() {
        let e = env();
        let target = e.start.parent().unwrap().join("대상 폴더 x");
        fs::create_dir(&target).unwrap();
        let (rc, pwd) = run(&e, sh, Some(target.to_str().unwrap()), 0, "");
        assert_eq!(
            (rc.as_str(), pwd.as_str()),
            ("rc=0", target.to_str().unwrap()),
            "{sh}"
        );
        assert_eq!(leftovers(&e), 0, "{sh}: temp file removed");
    }
}

#[test]
fn h_stays_when_file_is_empty_missing_dir_or_same_dir() {
    for sh in shells() {
        let e = env();
        let start = e.start.to_str().unwrap().to_string();
        let gone = e.start.join("gone");
        for fake in [Some(""), Some(gone.to_str().unwrap()), Some(&start[..])] {
            let (_, pwd) = run(&e, sh, fake, 0, "");
            assert_eq!(pwd, start, "{sh} {fake:?}");
        }
        let (_, pwd) = run(&e, sh, None, 0, "");
        assert_eq!(pwd, start, "{sh}: no write at all");
        assert_eq!(leftovers(&e), 0, "{sh}");
    }
}

#[test]
fn h_passes_arguments_and_keeps_the_exit_code() {
    for sh in shells() {
        let e = env();
        let (rc, _) = run(&e, sh, None, 3, "'my dir' --flag");
        assert_eq!(rc, "rc=3", "{sh}");
        let raw = fs::read(&e.args).unwrap();
        let got: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
        // NUL-terminated records: exactly two args plus the empty tail.
        assert_eq!(got, [&b"my dir"[..], b"--flag", b""], "{sh}");
    }
}

#[test]
fn h_handles_a_leading_dash_directory_name() {
    for sh in shells() {
        let e = env();
        let target = e.start.join("-dash");
        fs::create_dir(&target).unwrap();
        // Relative on purpose: `cd -- -dash` must not read it as an option.
        let (_, pwd) = run(&e, sh, Some("-dash"), 0, "");
        assert_eq!(pwd, target.to_str().unwrap(), "{sh}");
    }
}

#[test]
fn h_keeps_trailing_newlines_in_the_directory_name() {
    for sh in shells() {
        let e = env();
        let target = e.start.join("nl\n");
        fs::create_dir(&target).unwrap();
        let plain = e.start.join("nl");
        fs::create_dir(&plain).unwrap();
        let (_, pwd) = run(&e, sh, Some(target.to_str().unwrap()), 0, "");
        assert_eq!(pwd, target.to_str().unwrap(), "{sh}: trailing newline kept");
        assert_eq!(leftovers(&e), 0, "{sh}");
    }
}

#[test]
fn h_loads_and_live_reloads_managed_aliases() {
    for sh in shells() {
        let e = env();
        let xdg = e.start.parent().unwrap().join("xdg");
        let hdir_cfg = xdg.join("hdir");
        fs::create_dir_all(&hdir_cfg).unwrap();

        let mut initial = hdir::aliases::AliasStore::default();
        initial.upsert("greet_one", "printf hello-v1").unwrap();
        initial.upsert("temp_alias", "printf temp").unwrap();
        hdir::aliases::save_and_export(&hdir_cfg, &initial).unwrap();

        let mut updated = hdir::aliases::AliasStore::default();
        updated.upsert("greet_one", "printf hello-v2").unwrap();
        let updated_dir = e.start.parent().unwrap().join("updated");
        hdir::aliases::save_and_export(&updated_dir, &updated).unwrap();

        let fake = format!(
            "#!/bin/sh\ncp '{}' '{}'\ncp '{}' '{}'\nexit 0\n",
            updated_dir.join("aliases.sh").display(),
            hdir_cfg.join("aliases.sh").display(),
            updated_dir.join("aliases.fish").display(),
            hdir_cfg.join("aliases.fish").display(),
        );
        let fake_path = e.bin.join("hdir");
        common::write_script(&fake_path, &fake);

        let src = script(sh);
        let code = match sh {
            "fish" => format!(
                "source '{}'; \
                 set b (greet_one); \
                 set had (functions -q temp_alias; and echo yes; or echo no); \
                 h; \
                 set a (greet_one); \
                 set still (functions -q temp_alias; and echo yes; or echo no); \
                 printf '%s|%s|%s|%s' $b $had $a $still",
                src.display()
            ),
            "bash" => format!(
                "shopt -s expand_aliases; source '{}'; \
                 b=$(eval greet_one); \
                 if alias temp_alias >/dev/null 2>&1; then had=yes; else had=no; fi; \
                 h; \
                 a=$(eval greet_one); \
                 if alias temp_alias >/dev/null 2>&1; then still=yes; else still=no; fi; \
                 printf '%s|%s|%s|%s' \"$b\" \"$had\" \"$a\" \"$still\"",
                src.display()
            ),
            _ => format!(
                "source '{}'; \
                 b=$(eval greet_one); \
                 if alias temp_alias >/dev/null 2>&1; then had=yes; else had=no; fi; \
                 h; \
                 a=$(eval greet_one); \
                 if alias temp_alias >/dev/null 2>&1; then still=yes; else still=no; fi; \
                 printf '%s|%s|%s|%s' \"$b\" \"$had\" \"$a\" \"$still\"",
                src.display()
            ),
        };
        let path = format!(
            "{}:{}",
            e.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = shell_command(sh)
            .args(["-c", &code])
            .current_dir(&e.start)
            .env("PATH", path)
            .env("TMPDIR", &e.tmp)
            .env("XDG_CONFIG_HOME", &xdg)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{sh}: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout, "hello-v1|yes|hello-v2|no", "{sh}");
    }
}

/// Run `code` in `sh` with the wrapper's environment; returns (status, stdout).
fn run_code(e: &Env, sh: &str, code: &str, xdg: &Path, rc: i32) -> (Option<i32>, String) {
    let path = format!(
        "{}:{}",
        e.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = shell_command(sh)
        .args(["-c", code])
        .current_dir(&e.start)
        .env("PATH", path)
        .env("TMPDIR", &e.tmp)
        .env("XDG_CONFIG_HOME", xdg)
        .env("FAKE_ARGS", &e.args)
        .env("FAKE_RC", rc.to_string())
        .env_remove("FAKE_DIR")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn sourcing_survives_set_e_and_h_keeps_the_exit_code_of_hdir() {
    // bash and zsh only: `[[ -f x ]] && source x` as the last command of a
    // function returns 1 when the file is missing, which ends a profile run
    // under `set -e`
    for sh in shells().into_iter().filter(|s| *s != "fish") {
        let e = env();
        let base = e.start.parent().unwrap().to_path_buf();
        let src = script(sh);
        let xdg = base.join("xdg");
        fs::create_dir_all(xdg.join("hdir")).unwrap();

        // no aliases file
        let code = format!("set -e; source '{}'; echo survived", src.display());
        let (status, out) = run_code(&e, sh, &code, &xdg, 0);
        assert_eq!((status, out.as_str()), (Some(0), "survived\n"), "{sh}");

        // a file that fails is no reason to stop either, and h gives hdir's code
        fs::write(xdg.join("hdir/aliases.sh"), "false\nalias zz='echo zz'\n").unwrap();
        let code = format!(
            "set -e; source '{}'; echo loaded; h; echo after; false; echo unset",
            src.display()
        );
        let (status, out) = run_code(&e, sh, &code, &xdg, 0);
        // the user's `set -e` is still on at the end
        assert_eq!((status, out.as_str()), (Some(1), "loaded\nafter\n"), "{sh}");
        let code = format!("source '{}'; h; echo rc=$?", src.display());
        let (_, out) = run_code(&e, sh, &code, &xdg, 3);
        assert_eq!(out, "rc=3\n", "{sh}");
    }
}

#[test]
fn h_still_works_when_cat_rm_and_mktemp_are_aliased_and_without_home_under_set_u() {
    for sh in ["bash", "zsh"] {
        if !available(sh) {
            continue;
        }
        let e = env();
        let target = e.start.parent().unwrap().join("target dir");
        fs::create_dir(&target).unwrap();
        let src = script(sh);
        let code = format!(
            "shopt -s expand_aliases 2>/dev/null || :; set -u; alias cat='false'; alias rm='false'; alias mktemp='false'; \
             source '{}'; h; echo rc=$?; printf '%s' \"$PWD\"",
            src.display()
        );
        let path = format!(
            "{}:{}",
            e.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = shell_command(sh);
        c.args(["-c", &code])
            .current_dir(&e.start)
            .env("PATH", path)
            .env("TMPDIR", &e.tmp)
            .env_remove("HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("APPDATA")
            .env("FAKE_ARGS", &e.args)
            .env("FAKE_RC", "0")
            .env("FAKE_DIR", &target);
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "{sh}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.starts_with("rc=0\n"), "{sh}: {text}");
        assert_eq!(
            fs::canonicalize(text.split_once('\n').unwrap().1).unwrap(),
            fs::canonicalize(&target).unwrap(),
            "{sh}"
        );
        assert_eq!(leftovers(&e), 0, "{sh}: temp file removed");
    }
}

#[test]
fn bash_and_zsh_load_the_aliases_from_appdata_when_the_usual_file_is_missing() {
    for sh in ["bash", "zsh"] {
        if !available(sh) {
            continue;
        }
        let e = env();
        let base = e.start.parent().unwrap();
        let appdata = base.join("appdata");
        fs::create_dir_all(appdata.join("hdir")).unwrap();
        fs::write(
            appdata.join("hdir/aliases.sh"),
            "alias zz='echo from-appdata'\n",
        )
        .unwrap();
        let code = format!("source '{}'; alias zz", script(sh).display());
        let out = shell_command(sh)
            .args(["-c", &code])
            .current_dir(&e.start)
            .env("XDG_CONFIG_HOME", base.join("no-xdg"))
            .env("APPDATA", &appdata)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            text.contains("from-appdata"),
            "{sh}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
