//! `shell/hdir.ps1` against a fake `hdir` script that writes a chosen folder
//! into the `--cwd-file`. Runs wherever `pwsh` is installed (the Windows
//! gate); skipped elsewhere.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FAKE_HDIR: &str = r#"
if ($args[0] -ne '--cwd-file') { exit 64 }
[System.IO.File]::WriteAllText($env:FAKE_ARGS, (@($args | Select-Object -Skip 2) -join '|'))
if ($null -ne $env:FAKE_DIR) {
    [System.IO.File]::WriteAllText($args[1], $env:FAKE_DIR, (New-Object System.Text.UTF8Encoding $false))
}
exit [int]$env:FAKE_RC
"#;

/// A PowerShell for a test. PowerShell keeps one start-up cache per user
/// (`StartupProfileData-*`) that all its processes read and write; when tests
/// ran side by side, 7.6 met a damaged name in it and aborted after the right
/// answer (exit code 134). This asks .NET for more processors than there are
/// before it uses that cache; a PowerShell started by the test inherits it.
fn powershell(host: &str) -> Command {
    let mut c = Command::new(host);
    c.env("DOTNET_MultiCoreJitMinNumCpus", "7FFFFFFF");
    c
}

/// Whether pwsh runs here. On Windows and on GitHub it must: that is where
/// this integration is checked, so a missing pwsh fails instead of skipping.
fn pwsh() -> bool {
    let ok = powershell("pwsh")
        .args(["-NoProfile", "-Command", "exit 0"])
        .output()
        .is_ok_and(|o| o.status.success());
    let must = cfg!(windows) || std::env::var_os("GITHUB_ACTIONS").is_some();
    assert!(ok || !must, "pwsh must run here");
    ok
}

/// The cache can be sent to a folder of the test only on unix.
#[cfg(unix)]
#[test]
fn the_powershell_of_a_test_leaves_the_shared_start_up_cache_alone() {
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let caches_written = |switch: bool| {
        let cache = tempfile::tempdir().unwrap();
        let mut c = powershell("pwsh");
        if !switch {
            c.env_remove("DOTNET_MultiCoreJitMinNumCpus");
        }
        // (the inner one gets what the outer one was given)
        let inner = "pwsh -NoProfile -Command \"'in'\"";
        let out = c
            .args(["-NoProfile", "-Command", inner])
            .env("XDG_CACHE_HOME", cache.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "in");
        fs::read_dir(cache.path().join("powershell"))
            .expect("PowerShell keeps something there in any case")
            .flatten()
            .filter(|f| {
                let name = f.file_name();
                name.to_string_lossy().starts_with("StartupProfileData")
            })
            .count()
    };
    assert_ne!(caches_written(false), 0, "this is where it would be");
    assert_eq!(caches_written(true), 0);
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
    let mut c = powershell("pwsh");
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
    let out = powershell("pwsh")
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

/// The shells to try: pwsh, and Windows PowerShell 5.1 where Windows has it.
fn hosts() -> Vec<&'static str> {
    // On Windows pwsh must run (`pwsh()` fails the test); elsewhere the
    // tests that need it say so and do nothing
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return Vec::new();
    }
    let mut v = vec!["pwsh"];
    if cfg!(windows)
        && Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "exit 0"])
            .output()
            .is_ok_and(|o| o.status.success())
    {
        v.push("powershell.exe");
    }
    v
}

/// `bin` in front of the PATH of this process, joined the way the platform does.
fn path_with(bin: &Path) -> String {
    let mut dirs = vec![bin.to_path_buf()];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(dirs)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Run `code` in a fresh `host` (no profile); returns stdout.
fn host_run(host: &str, e: &Env, code: &str) -> String {
    let out = powershell(host)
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
        "{host}: {stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Run `code` in a fresh pwsh (no profile); returns stdout.
fn pwsh_run(e: &Env, code: &str) -> String {
    host_run("pwsh", e, code)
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

#[test]
fn expanded_lines_hand_programs_the_right_arguments() {
    use hdir::aliases::{ExpandContext, Quote, Slot, expand_template};
    if !pwsh() {
        eprintln!("skipped: no pwsh");
        return;
    }
    let t = |s: &str| Slot::Text(s.to_string());
    let ctx = ExpandContext {
        file: t("it's a 한글 file.txt"),
        selected: vec![t("a b.txt"), t("c.txt")],
        dir: t(r"C:\w d"),
        other: t(r"D:\other dir"),
        name: t("my file"),
        quote: Quote::PowerShell,
    };
    for host in hosts() {
        let e = env();
        let script = e.start.join("args.ps1");
        fs::write(&script, "$args | ForEach-Object { '[' + $_ + ']' }").unwrap();
        // a native program (pwsh itself) and a function get the same arguments
        let native = format!(
            "pwsh -NoProfile -ExecutionPolicy Bypass -File '{}'",
            script.display()
        );
        let func = "function f { $args | ForEach-Object { '[' + $_ + ']' } }; f";
        for (tpl, want) in [
            (
                "echo {dir}/{file}",
                vec!["[echo]", "[C:\\w d/it's a 한글 file.txt]"],
            ),
            ("echo {name}.bak", vec!["[echo]", "[my file.bak]"]),
            (
                "echo {file} {other}",
                vec!["[echo]", "[it's a 한글 file.txt]", "[D:\\other dir]"],
            ),
            ("echo {sel}", vec!["[echo]", "[a b.txt]", "[c.txt]"]),
            (
                "echo out={dir}\\{name}.txt x",
                vec!["[echo]", "[out=C:\\w d\\my file.txt]", "[x]"],
            ),
        ] {
            let line = expand_template(tpl, &ctx).unwrap();
            for prog in [native.as_str(), func] {
                let out = host_run(
                    host,
                    &e,
                    &format!("$ErrorActionPreference='Stop'; {prog} {line}"),
                );
                let got: Vec<&str> = out.lines().collect();
                assert_eq!(got, want, "{host} {prog} {line}");
            }
        }
    }
}

/// What `name` is in a fresh PowerShell here. Off Windows, PowerShell leaves
/// the names of the system's own programs alone: they are no aliases there.
fn original(name: &str) -> Option<&'static str> {
    if !cfg!(windows) && ["ls", "cat", "sort", "cp"].contains(&name) {
        return None;
    }
    Some(match name {
        "ls" | "dir" => "Get-ChildItem",
        "cat" | "gc" => "Get-Content",
        "echo" => "Write-Output",
        "sort" => "Sort-Object",
        "cp" => "Copy-Item",
        _ => panic!("no original known for {name}"),
    })
}

/// An aliases script exported for `items`, loaded inside a function like `h` does.
fn load_code(files: &[&Path]) -> String {
    let mut c = String::from("$ErrorActionPreference='Stop'; function load($p) { . $p }; ");
    for f in files {
        c.push_str(&format!("load '{}'; ", f.display()));
    }
    c
}

#[test]
fn built_in_powershell_aliases_are_replaced_and_come_back() {
    for host in hosts() {
        let e = env();
        let names = ["ls", "cat", "dir", "echo", "gc", "sort", "cp"];
        let items: Vec<(String, String)> = names
            .iter()
            .map(|n| (n.to_string(), format!("Write-Output ours-{n}")))
            .collect();
        let refs: Vec<(&str, &str)> = items
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let first = export_ps1(&e, &refs);
        let keep = e.start.parent().unwrap().join("first.ps1");
        fs::copy(&first, &keep).unwrap();
        let second = export_ps1(&e, &[]);
        let list = names.join("','");
        let code = format!(
            "{} foreach ($n in '{list}') {{ [Console]::WriteLine('on:' + $n + '=' + (& $n)) }}; \
             load '{}'; \
             foreach ($n in '{list}') {{ [Console]::WriteLine('off:' + $n + '=' + (Get-Command $n).CommandType + ':' + (Get-Command $n).Definition) }}",
            load_code(&[&keep]),
            second.display()
        );
        let out = host_run(host, &e, &code);
        for n in names {
            assert!(out.contains(&format!("on:{n}=ours-{n}")), "{host}\n{out}");
        }
        for n in names {
            let want = match original(n) {
                Some(real) => format!("off:{n}=Alias:{real}"),
                None => format!("off:{n}=Application:"),
            };
            assert!(out.contains(&want), "{host} {want}\n{out}");
        }
    }
}

#[test]
fn a_self_named_alias_calls_the_original_alias_or_function_and_survives_a_reload() {
    for host in hosts() {
        let e = env();
        // an alias and a function on Windows; elsewhere `ls` and `mkdir` are
        // programs, so an alias that exists everywhere and a program
        let (list, mkdir, was) = if cfg!(windows) {
            ("ls", "mkdir -Force", "Function")
        } else {
            ("gci", "mkdir -p", "Application")
        };
        let list_cmd = format!("{list} -Name");
        let ps1 = export_ps1(&e, &[("mkdir", mkdir), (list, list_cmd.as_str())]);
        let keep = e.start.parent().unwrap().join("self.ps1");
        fs::copy(&ps1, &keep).unwrap();
        let empty = export_ps1(&e, &[]);
        let code = format!(
            "{} load '{}'; \
             mkdir d1 | Out-Null; mkdir d1 | Out-Null; \
             [Console]::WriteLine('ls=' + (({list}) -join '|')); \
             load '{}'; \
             mkdir d1 | Out-Null; [Console]::WriteLine('again=' + (({list}) -join '|')); \
             load '{}'; \
             [Console]::WriteLine('ls-off=' + (Get-Command {list}).Definition + ' mkdir-off=' + (Get-Command mkdir).CommandType)",
            load_code(&[&keep]),
            keep.display(),
            keep.display(),
            empty.display()
        );
        let out = host_run(host, &e, &code);
        assert!(out.contains("ls=d1"), "{host}\n{out}");
        assert!(out.contains("again=d1"), "{host}\n{out}");
        assert!(
            out.contains(&format!("ls-off=Get-ChildItem mkdir-off={was}")),
            "{host}\n{out}"
        );
    }
}

#[test]
fn pipe_input_reaches_the_command_of_an_alias() {
    for host in hosts() {
        let e = env();
        let (cmd, want) = if cfg!(windows) {
            ("findstr /i", "foo")
        } else {
            ("grep -i", "foo")
        };
        let ps1 = export_ps1(
            &e,
            &[("fs", cmd), ("two", "Write-Output a; Write-Output b")],
        );
        let code = format!(
            "$ErrorActionPreference='Stop'; . '{}'; \
             [Console]::WriteLine('piped=' + (('a','FOO','b') | fs foo)); \
             [Console]::WriteLine('two=' + ((two) -join '|'))",
            ps1.display()
        );
        let out = host_run(host, &e, &code);
        assert!(
            out.contains(&format!("piped={}", want.to_uppercase())),
            "{host}\n{out}"
        );
        assert!(out.contains("two=a|b"), "{host}\n{out}");
    }
}

#[test]
fn h_is_defined_and_keeps_the_exit_code_when_the_aliases_file_throws() {
    for host in hosts() {
        let e = env();
        let appdata = e.start.parent().unwrap().join("appdata");
        fs::create_dir_all(appdata.join("hdir")).unwrap();
        fs::write(appdata.join("hdir/aliases.ps1"), "throw 'boom'").unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/hdir.ps1");
        let code = format!(
            "$ErrorActionPreference='Stop'; $env:APPDATA='{}'; $env:FAKE_ARGS='{}'; $env:FAKE_RC='3'; \
             $env:PATH='{}'; \
             $w = @(. '{}' 3>&1 | ForEach-Object {{ \"$_\" }}); \
             h; $rc = $LASTEXITCODE; \
             [Console]::WriteLine('rc=' + $rc + ' defined=' + [bool](Get-Command h -CommandType Function) + ' warned=' + ($w -join ' ').Contains('boom'))",
            appdata.display(),
            e.args.display(),
            path_with(&e.bin),
            src.display()
        );
        let out = host_run(host, &e, &code);
        assert!(
            out.contains("rc=3 defined=True warned=True"),
            "{host}\n{out}"
        );
    }
}

/// `. hdir.ps1` with a config folder of its own and the fake hdir first in PATH.
fn loader_prelude(e: &Env, appdata: &Path, rc: i32) -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/hdir.ps1");
    format!(
        "$env:APPDATA='{}'; $env:FAKE_ARGS='{}'; $env:FAKE_RC='{rc}'; \
         $env:PATH='{}'; . '{}'; ",
        appdata.display(),
        e.args.display(),
        path_with(&e.bin),
        src.display()
    )
}

#[test]
fn built_in_aliases_survive_every_reload_through_the_real_loader() {
    for host in hosts() {
        let e = env();
        let base = e.start.parent().unwrap().to_path_buf();
        let appdata = base.join("appdata");
        fs::create_dir_all(appdata.join("hdir")).unwrap();
        let names = ["ls", "cp", "echo", "dir", "cat", "gc"];
        let items: Vec<(String, String)> = names
            .iter()
            .map(|n| (n.to_string(), format!("Write-Output ours-{n}")))
            .collect();
        let refs: Vec<(&str, &str)> = items
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let full = export_ps1(&e, &refs);
        fs::copy(&full, appdata.join("hdir/aliases.ps1")).unwrap();
        let empty_src = export_ps1(&e, &[]);
        let empty = base.join("empty.ps1");
        fs::copy(&empty_src, &empty).unwrap();
        let list = names.join("','");
        let code = format!(
            "$ErrorActionPreference='Stop'; $WarningPreference='Stop'; {} \
             function chk($tag) {{ foreach ($n in '{list}') {{ \
               [Console]::WriteLine($tag + ' ' + $n + '=' + (Get-Alias -Name $n -Scope Global).Definition + '|' + (& $n)) }} }}; \
             chk 'load0'; \
             foreach ($i in 1..3) {{ _hdir_load_aliases; chk \"reload$i\" }}; \
             Copy-Item -LiteralPath '{}' -Destination '{}' -Force; \
             _hdir_load_aliases; \
             foreach ($n in '{list}') {{ $a = Get-Alias -Name $n -Scope Global -ErrorAction SilentlyContinue; \
               [Console]::WriteLine('off ' + $n + '=' + $(if ($a) {{ $a.Definition }} else {{ 'no alias' }}) + '.') }}",
            loader_prelude(&e, &appdata, 0),
            empty.display(),
            appdata.join("hdir/aliases.ps1").display()
        );
        let out = host_run(host, &e, &code);
        for tag in ["load0", "reload1", "reload2", "reload3"] {
            for n in names {
                assert!(
                    out.contains(&format!("{tag} {n}=_hdir_a_{n}|ours-{n}")),
                    "{host} {tag} {n}\n{out}"
                );
            }
        }
        for n in names {
            let want = format!("off {n}={}.", original(n).unwrap_or("no alias"));
            assert!(out.contains(&want), "{host} {want}\n{out}");
        }
    }
}

#[test]
fn the_export_and_the_loader_work_under_strict_mode() {
    for host in hosts() {
        let e = env();
        let base = e.start.parent().unwrap().to_path_buf();
        let appdata = base.join("appdata");
        fs::create_dir_all(appdata.join("hdir")).unwrap();
        let full = export_ps1(
            &e,
            &[
                ("gg", "Write-Output hello"),
                ("ls", "ls -Name"),
                ("cp", "Write-Output mine"),
                ("nt", "Write-Output hi @args # note"),
            ],
        );
        fs::copy(&full, appdata.join("hdir/aliases.ps1")).unwrap();
        let code = format!(
            "Set-StrictMode -Version Latest; $ErrorActionPreference='Stop'; $WarningPreference='Stop'; {} \
             _hdir_load_aliases; _hdir_load_aliases; \
             [Console]::WriteLine('gg=' + (gg)); \
             [Console]::WriteLine('cp=' + (cp)); \
             [Console]::WriteLine('ls=ok' + @(ls).Count); \
             [Console]::WriteLine('nt=' + ((nt there) -join '|')); \
             h one; [Console]::WriteLine('rc=' + $LASTEXITCODE)",
            loader_prelude(&e, &appdata, 3)
        );
        let out = host_run(host, &e, &code);
        for want in ["gg=hello", "cp=mine", "ls=ok", "nt=hi|there", "rc=3"] {
            assert!(out.contains(want), "{host}: {want}\n{out}");
        }
    }
}

const HOSTILE: &[&str] = &[
    "$(echo PWNED)",
    "a; echo PWNED #",
    "x' ; echo PWNED ; '",
    "`echo PWNED`",
    "x\u{2019} ; echo PWNED ; \u{2019}",
    "\"; echo PWNED; \"",
    "-rf",
    "한글 파일",
];

#[test]
fn accepted_templates_hand_programs_exactly_the_name_whatever_it_holds() {
    use hdir::aliases::{ExpandContext, Quote, Slot, expand_template};
    for host in hosts() {
        let e = env();
        let script = e.start.join("args.ps1");
        fs::write(&script, "$args | ForEach-Object { '[' + $_ + ']' }").unwrap();
        let native = format!(
            "pwsh -NoProfile -ExecutionPolicy Bypass -File '{}'",
            script.display()
        );
        let func = "function show { $args | ForEach-Object { '[' + $_ + ']' } }; show";
        for name in HOSTILE {
            let t = |s: &str| Slot::Text(s.to_string());
            let ctx = ExpandContext {
                file: t(name),
                selected: vec![t(name), t("second one")],
                dir: t("C:\\w d"),
                other: t("D:\\other"),
                name: t(name),
                quote: Quote::PowerShell,
            };
            let lead = if name.starts_with('-') { "./" } else { "" };
            for (tpl, want) in [
                (
                    "echo {file}",
                    vec!["[echo]".into(), format!("[{lead}{name}]")],
                ),
                (
                    "echo {name}.bak {dir}",
                    vec![
                        "[echo]".into(),
                        format!("[{lead}{name}.bak]"),
                        "[C:\\w d]".into(),
                    ],
                ),
                (
                    "echo {sel}",
                    vec![
                        "[echo]".into(),
                        format!("[{lead}{name}]"),
                        "[second one]".into(),
                    ],
                ),
            ] {
                let line = expand_template(tpl, &ctx).unwrap();
                for prog in [native.as_str(), func] {
                    // Windows PowerShell 5.1 drops a `"` inside an argument for
                    // a program (its own old quoting bug): not code, but the
                    // program does not get the name
                    if host == "powershell.exe" && prog == native && name.contains('"') {
                        continue;
                    }
                    let out = host_run(
                        host,
                        &e,
                        &format!("$ErrorActionPreference='Stop'; {prog} {line}"),
                    );
                    let got: Vec<&str> = out.lines().collect();
                    assert!(!got.contains(&"PWNED"), "{host} {name} {line}\n{out}");
                    assert_eq!(got, want, "{host} {prog} {line}");
                }
            }
        }
    }
}
