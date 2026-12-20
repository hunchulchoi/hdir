//! `shell/hdir.ps1` against a fake `hdir` script that writes a chosen folder
//! into the `--cwd-file`. Runs wherever `pwsh` is installed (the Windows
//! gate); skipped elsewhere.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE_HDIR: &str = r#"
if ($args[0] -ne '--cwd-file') { exit 64 }
[System.IO.File]::WriteAllText($env:FAKE_ARGS, ($args[2..($args.Count)] -join '|'))
if ($null -ne $env:FAKE_DIR) {
    [System.IO.File]::WriteAllText($args[1], $env:FAKE_DIR, (New-Object System.Text.UTF8Encoding $false))
}
exit [int]$env:FAKE_RC
"#;

/// Whether pwsh runs here. On Windows it must: the Windows gate is where
/// this integration is checked, so a missing pwsh fails instead of skipping.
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
    bin: PathBuf,
    start: PathBuf,
    args: PathBuf,
}

fn env() -> Env {
    let root = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(root.path()).unwrap();
    let base = PathBuf::from(base.to_string_lossy().trim_start_matches(r"\\?\"));
    let (bin, start) = (base.join("bin"), base.join("start"));
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&start).unwrap();
    fs::write(bin.join("hdir.ps1"), FAKE_HDIR).unwrap();
    Env {
        args: base.join("args"),
        _root: root,
        bin,
        start,
    }
}

/// Dot-source the wrapper, call `h` with `args`; returns (rc, location).
fn run(e: &Env, fake_dir: Option<&str>, rc: i32, args: &str) -> (String, String) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/hdir.ps1");
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path = format!(
        "{}{sep}{}",
        e.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let code = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         . '{}'; h {args}; \
         Write-Output (\"rc=\" + $LASTEXITCODE); Write-Output (Get-Location).ProviderPath",
        src.display()
    );
    let mut c = Command::new("pwsh");
    c.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &code,
    ])
    .current_dir(&e.start)
    .env("PATH", path)
    // the wrapper loads the aliases of the config folder: not the real one
    .env("APPDATA", e.start.parent().unwrap().join("no-appdata"))
    .env("XDG_CONFIG_HOME", e.start.parent().unwrap().join("no-xdg"))
    .env("FAKE_ARGS", &e.args)
    .env("FAKE_RC", rc.to_string());
    match fake_dir {
        Some(d) => c.env("FAKE_DIR", d),
        None => c.env_remove("FAKE_DIR"),
    };
    let out = c.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut lines = text.lines().filter(|l| !l.is_empty());
    let rc = lines.next().unwrap_or_default().to_string();
    let loc = lines.next().unwrap_or_default().to_string();
    (rc, loc)
}

#[test]
fn h_changes_to_the_folder_hdir_reports() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    let target = e.start.parent().unwrap().join("한글 it's 폴더");
    fs::create_dir(&target).unwrap();
    let (rc, loc) = run(&e, Some(&target.to_string_lossy()), 0, "-x 'a b'");
    assert_eq!(
        (rc.as_str(), loc.as_str()),
        ("rc=0", &*target.to_string_lossy())
    );
    assert_eq!(
        fs::read_to_string(&e.args).unwrap(),
        "-x|a b",
        "arguments pass through"
    );
}

#[test]
fn h_stays_put_without_a_folder_and_keeps_the_exit_code() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    let here = e.start.to_string_lossy().into_owned();
    // quit without cd: an empty file
    assert_eq!(run(&e, Some(""), 0, ""), ("rc=0".into(), here.clone()));
    // a folder that does not exist
    let gone = e.start.join("gone").to_string_lossy().into_owned();
    assert_eq!(run(&e, Some(&gone), 0, ""), ("rc=0".into(), here.clone()));
    // hdir failed: its exit code comes back
    assert_eq!(run(&e, None, 3, ""), ("rc=3".into(), here));
}

#[test]
fn h_loads_and_live_reloads_managed_aliases() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    let appdata = e.start.parent().unwrap().join("appdata");
    let hdir_cfg = appdata.join("hdir");
    fs::create_dir_all(&hdir_cfg).unwrap();

    // 1. Existing aliases.ps1 is loaded when shell/hdir.ps1 is sourced.
    let mut initial = hdir::aliases::AliasStore::default();
    initial
        .upsert("greet_one", "Write-Output 'hello-v1'")
        .unwrap();
    initial.upsert("temp_alias", "Write-Output 'temp'").unwrap();
    hdir::aliases::save_and_export(&hdir_cfg, &initial).unwrap();

    // 2. Fake hdir updates aliases.ps1 while running: edits greet_one and removes temp_alias.
    let mut updated = hdir::aliases::AliasStore::default();
    updated
        .upsert("greet_one", "Write-Output 'hello-v2'")
        .unwrap();
    let updated_ps1 = hdir::aliases::render_ps1(&updated);
    let updated_file = e.start.parent().unwrap().join("updated_aliases.ps1");
    fs::write(&updated_file, updated_ps1).unwrap();

    let fake_hdir = format!(
        r#"
if ($args[0] -ne '--cwd-file') {{ exit 64 }}
Copy-Item -LiteralPath '{}' -Destination '{}' -Force
exit 0
"#,
        updated_file.display(),
        hdir_cfg.join("aliases.ps1").display()
    );
    fs::write(e.bin.join("hdir.ps1"), fake_hdir).unwrap();

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/hdir.ps1");
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path = format!(
        "{}{sep}{}",
        e.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let code = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         . '{}'; \
         $before = (greet_one); \
         $hadTempBefore = [bool](Get-Command temp_alias -ErrorAction SilentlyContinue); \
         h; \
         $after = (greet_one extra-arg) -join '|'; \
         $hasTempAfter = [bool](Get-Command temp_alias -ErrorAction SilentlyContinue); \
         Write-Output \"$before|$hadTempBefore|$after|$hasTempAfter\"",
        src.display()
    );
    let out = Command::new("pwsh")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &code,
        ])
        .current_dir(&e.start)
        .env("PATH", path)
        .env("APPDATA", &appdata)
        .env("XDG_CONFIG_HOME", &appdata)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout, "hello-v1|True|hello-v2|extra-arg|False");
}

/// Run `code` in a fresh pwsh (no profile); returns stdout.
fn pwsh_run(e: &Env, code: &str) -> String {
    let out = Command::new("pwsh")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {code}"),
        ])
        .current_dir(&e.start)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Export `aliases` to a script in the test folder; returns its path.
fn export_ps1(e: &Env, items: &[(&str, &str)]) -> PathBuf {
    let mut store = hdir::aliases::AliasStore::default();
    for (name, cmd) in items {
        store.add(name, cmd).unwrap();
    }
    let dir = e.start.parent().unwrap().join("export");
    hdir::aliases::save_and_export(&dir, &store).unwrap();
    dir.join("aliases.ps1")
}

#[test]
fn a_broken_alias_is_skipped_with_a_warning_and_the_others_still_load() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    let ps1 = export_ps1(
        &e,
        &[
            ("bad_brace", "Write-Output }"),
            ("bad_quote", "Write-Output 'open"),
            ("bad_hash", "Write-Output lost # comment"),
            ("good_one", "Write-Output ok"),
            ("curly", "Write-Output \u{2018}cu rly\u{2019}"),
            ("good_two", "Write-Output two"),
        ],
    );
    // the script is loaded as a whole under `Stop`: a broken alias must not stop it
    let code = format!(
        "$ErrorActionPreference='Stop'; \
         $w = @(. '{}' 3>&1 | ForEach-Object {{ \"$_\" }}); \
         Write-Output ('warnings=' + (($w -join ' || ') -replace '\\s+', ' ')); \
         Write-Output ('good=' + (good_one) + '|' + (good_two) + '|' + (curly)); \
         foreach ($n in 'bad_brace','bad_quote','bad_hash') {{ \
           Write-Output ($n + '=' + [bool](Get-Command $n -ErrorAction SilentlyContinue)) }}",
        ps1.display()
    );
    let out = pwsh_run(&e, &code);
    let lines: Vec<&str> = out.lines().collect();
    let warnings = lines
        .iter()
        .find(|l| l.starts_with("warnings="))
        .unwrap_or_else(|| panic!("{out}"));
    for bad in ["'bad_brace'", "'bad_quote'", "'bad_hash'"] {
        assert!(warnings.contains(bad), "{warnings}");
    }
    assert!(warnings.contains("hdir:"), "{warnings}");
    for good in ["good_one", "good_two", "curly"] {
        assert!(!warnings.contains(good), "{warnings}");
    }
    assert!(lines.contains(&"good=ok|two|cu rly"), "{out}");
    for bad in ["bad_brace", "bad_quote", "bad_hash"] {
        assert!(lines.contains(&format!("{bad}=False").as_str()), "{out}");
    }
}

#[test]
fn an_alias_named_like_its_command_calls_the_real_one_and_passes_arguments() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    // `write-output` = `Write-Output pre` would call itself for ever
    let ps1 = export_ps1(&e, &[("write-output", "Write-Output pre")]);
    // (the function now stands before the cmdlet: print with .NET, not with it)
    let code = format!(
        "$ErrorActionPreference='Stop'; . '{}'; \
         [Console]::WriteLine('self=' + ((write-output 'a b' 'c d') -join '|')); \
         [Console]::WriteLine('Self=' + ((Write-Output 'x') -join '|'))",
        ps1.display()
    );
    let out = pwsh_run(&e, &code);
    assert!(out.contains("self=pre|a b|c d"), "{out}");
    // a call in other letters is the same function
    assert!(out.contains("Self=pre|x"), "{out}");

    // another name keeps the plain command, and the arguments pass as they are
    let ps1 = export_ps1(&e, &[("say", "Write-Output pre")]);
    let code = format!(
        "$ErrorActionPreference='Stop'; . '{}'; \
         Write-Output ('say=' + ((say 'a b' \"it's\" '한글 파일') -join '|'))",
        ps1.display()
    );
    let out = pwsh_run(&e, &code);
    assert!(out.contains("say=pre|a b|it's|한글 파일"), "{out}");
}

#[test]
fn reloading_replaces_the_aliases_in_the_session_and_keeps_them_global() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let e = env();
    let first = export_ps1(&e, &[("one", "Write-Output 1"), ("two", "Write-Output 2")]);
    let keep = e.start.parent().unwrap().join("first.ps1");
    fs::copy(&first, &keep).unwrap();
    let second = export_ps1(&e, &[("one", "Write-Output 11")]);
    let code = format!(
        "$ErrorActionPreference='Stop'; \
         function load($p) {{ . $p }}; \
         load '{}'; $a = \"$(one)/$(two)\"; \
         load '{}'; $b = \"$(one)/$([bool](Get-Command two -ErrorAction SilentlyContinue))\"; \
         Write-Output \"$a $b\"",
        keep.display(),
        second.display()
    );
    assert_eq!(pwsh_run(&e, &code), "1/2 11/False");
}
