#![cfg(windows)]
//! `scripts/get.ps1` end to end, in Windows PowerShell 5.1 and PowerShell 7:
//! the releases are on a server of the test on 127.0.0.1, `hdir.exe` is a
//! small program made here, LOCALAPPDATA is a temp folder, and the user's PATH
//! is a file (`HDIR_GET_TEST_PATH`). Only on the hosted runner one test uses
//! the real one, in the registry.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

const HOSTS: [&str; 2] = ["powershell", "pwsh"];
const KEPT: &str = r"%USERPROFILE%\bin;C:\Some Tools\";

/// See `tests/install_ps1.rs`: no start-up cache shared by all of them.
fn powershell(host: &str) -> Command {
    let mut c = Command::new(host);
    c.env("DOTNET_MultiCoreJitMinNumCpus", "7FFFFFFF")
        .args(["-NoProfile", "-NonInteractive"])
        .stdin(Stdio::null());
    c
}

fn plain(p: &Path) -> PathBuf {
    let p = fs::canonicalize(p).unwrap();
    PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))
}

/// The zips of the versions 9.9.1 and 9.9.2 (which has one file less and one
/// more) and `bad.zip`, whose program says another version; with their sums.
fn zips() -> &'static HashMap<String, Vec<u8>> {
    static MADE: OnceLock<HashMap<String, Vec<u8>>> = OnceLock::new();
    MADE.get_or_init(|| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = plain(tmp.path());
        let script = r##"
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $env:MADE
foreach ($v in '9.9.1', '9.9.2') {
    $null = New-Item -ItemType Directory "$v\shell"
    $code = 'class P { static int Main(string[] a) { if (a.Length > 0) { System.Console.WriteLine("hdir ' + $v +
        '"); return 0; } System.Threading.Thread.Sleep(120000); return 0; } }'
    Set-Content -LiteralPath "$v.cs" -Value $code
    & "$([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory())csc.exe" /nologo "/out:$v\hdir.exe" "$v.cs"
    Copy-Item "$v\hdir.exe" "$v\hdir-gui.exe"
    Set-Content -LiteralPath "$v\shell\hdir.ps1" -Value "# $v"
    Set-Content -LiteralPath "$v\only-$v.txt" -Value $v
}
$null = New-Item -ItemType Directory bad
Copy-Item 9.9.1\* bad -Recurse
foreach ($n in '9.9.1', '9.9.2', 'bad') {
    Compress-Archive -Path "$n\*" -DestinationPath "$n.zip"
    (Get-FileHash -LiteralPath "$n.zip" -Algorithm SHA256).Hash.ToLower() + '  a.zip' | Set-Content -LiteralPath "$n.sha256" -Encoding ASCII
}
"##;
        // (5.1: it has the folder of a csc.exe)
        let out = powershell("powershell")
            .args(["-ExecutionPolicy", "Bypass", "-Command", script])
            .env("MADE", &dir)
            .env_remove("PSModulePath")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        ["9.9.1", "9.9.2", "bad"]
            .iter()
            .flat_map(|n| [format!("{n}.zip"), format!("{n}.sha256")])
            .map(|n| (n.clone(), fs::read(dir.join(&n)).unwrap()))
            .collect()
    })
}

type Pages = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// Answers from `pages`; `/releases/latest` leads to the tag that is there.
fn serve(pages: Pages) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let own = base.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut first, mut line) = (String::new(), String::new());
            let _ = reader.read_line(&mut first);
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let path = first.split(' ').nth(1).unwrap_or_default().to_string();
            let page = pages.lock().unwrap().get(&path).cloned();
            let (head, body) = match page {
                Some(tag) if path == "/releases/latest" => {
                    let tag = String::from_utf8(tag).unwrap();
                    let to = format!("302 Found\r\nLocation: {own}/releases/tag/{tag}");
                    (to, Vec::new())
                }
                Some(body) => (
                    "200 OK\r\nContent-Type: text/plain; charset=utf-8".into(),
                    body,
                ),
                None => ("404 Not Found".to_string(), Vec::new()),
            };
            let length = body.len();
            let _ = write!(
                stream,
                "HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(&body);
            // (closed with something unread, Windows would cut the answer off)
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        }
    });
    base
}

struct Env {
    _root: tempfile::TempDir,
    base: PathBuf,
    url: String,
    pages: Pages,
    host: &'static str,
}

fn env(host: &'static str) -> Env {
    let root = tempfile::tempdir().unwrap();
    // (a user's name may have a blank and Korean in it)
    let base = plain(root.path()).join("사용자 a'b");
    fs::create_dir_all(base.join("tmp")).unwrap();
    fs::write(base.join("path.txt"), KEPT).unwrap();
    let pages = Pages::default();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/get.ps1");
    pages
        .lock()
        .unwrap()
        .insert("/get.ps1".into(), fs::read(script).unwrap());
    let url = serve(pages.clone());
    let env = Env {
        _root: root,
        base,
        url,
        pages,
        host,
    };
    env.release("9.9.1", "9.9.1");
    env
}

impl Env {
    /// The latest release is `version`, with that zip.
    fn release(&self, version: &str, zip: &str) {
        let at = format!("/releases/download/v{version}/hdir-{version}-x86_64-pc-windows-msvc.zip");
        let mut pages = self.pages.lock().unwrap();
        pages.insert("/releases/latest".into(), format!("v{version}").into());
        pages.insert(
            format!("{at}.sha256"),
            zips()[&format!("{zip}.sha256")].clone(),
        );
        pages.insert(at, zips()[&format!("{zip}.zip")].clone());
    }
    fn page(&self, end: &str, body: Option<&[u8]>) {
        let mut pages = self.pages.lock().unwrap();
        let key = pages.keys().find(|k| k.ends_with(end)).unwrap().clone();
        match body {
            Some(body) => pages.insert(key, body.to_vec()),
            None => pages.remove(&key),
        };
    }
    fn dir(&self) -> PathBuf {
        self.base.join(r"local\Programs\hdir")
    }
    fn path(&self) -> String {
        fs::read_to_string(self.base.join("path.txt")).unwrap()
    }
    fn files(&self) -> Vec<String> {
        fn walk(dir: &Path, top: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(dir).into_iter().flatten() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, top, out);
                } else {
                    out.push(p.strip_prefix(top).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir(), &self.dir(), &mut out);
        out.sort();
        out
    }
    fn version(&self) -> String {
        let out = Command::new(self.dir().join("hdir.exe"))
            .arg("--version")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// What a run left beside the folder.
    fn left(&self) -> Vec<String> {
        fs::read_dir(self.base.join(r"local\Programs"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".hdir"))
            .collect()
    }

    /// As a user does it, `irm <address> | iex`, with what went on after it.
    fn get(&self) -> String {
        self.run("Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\" | Invoke-Expression")
    }
    fn uninstall(&self) -> String {
        self.run(
            "& ([scriptblock]::Create((Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\"))) -Uninstall",
        )
    }
    fn run(&self, command: &str) -> String {
        self.run_with(command, |c| {
            c.env("HDIR_GET_TEST_PATH", self.base.join("path.txt"));
        })
    }
    /// While another one runs: what is left is not to be looked at.
    fn run_beside(&self) {
        let get = "Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\" | Invoke-Expression";
        self.start(get, |c| {
            c.env("HDIR_GET_TEST_PATH", self.base.join("path.txt"));
        });
    }
    fn run_with(&self, command: &str, more: impl Fn(&mut Command)) -> String {
        let text = self.start(command, more);
        assert_eq!(self.left(), Vec::<String>::new(), "{text}");
        text
    }
    fn start(&self, command: &str, more: impl Fn(&mut Command)) -> String {
        let command = format!(
            "[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false; Set-Alias word notepad; \
             $was = @(Get-ChildItem variable:, function: | ForEach-Object Name) + 'LASTEXITCODE', 'was', '_', 'PSItem'; \
             try {{ {command} }} catch {{ \"FAILED $($_.Exception.Message)\" }}; \
             \"ALIVE $ErrorActionPreference $ProgressPreference [$(@(Get-ChildItem variable:, function: | ForEach-Object Name | Where-Object {{ $was -notcontains $_ }}))]\"; \
             \"FOUND $(@(Get-Command hdir -CommandType Application -ErrorAction Ignore)[0].Path)\""
        );
        let mut c = powershell(self.host);
        // (the policy of a Windows as it comes: nothing of a script file)
        c.args(["-ExecutionPolicy", "Restricted", "-Command", &command])
            .env("LOCALAPPDATA", self.base.join("local"))
            .env("APPDATA", self.base.join("roaming"))
            .env("TEMP", self.base.join("tmp"))
            .env("TMP", self.base.join("tmp"))
            .env("HDIR_GET_TEST_URL", &self.url)
            .env("HDIR_LANG", "en")
            .env("PATH", clean_path());
        if self.host == "powershell" {
            c.env_remove("PSModulePath"); // that of a pwsh above
        }
        more(&mut c);
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("ALIVE Continue Continue []"), "{out:?}");
        text
    }
}

/// PATH without another hdir.
fn clean_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    std::env::join_paths(std::env::split_paths(&path).filter(|d| !d.join("hdir.exe").exists()))
        .unwrap()
}

/// `test` in both, side by side.
fn both(test: impl Fn(Env) + Sync) {
    std::thread::scope(|s| {
        for host in HOSTS {
            let test = &test;
            s.spawn(move || test(env(host)));
        }
    });
}

const ALL: [&str; 5] = [
    "hdir-files.txt",
    "hdir-gui.exe",
    "hdir.exe",
    "only-9.9.1.txt",
    r"shell\hdir.ps1",
];

#[test]
fn it_installs_the_latest_release_and_a_rerun_changes_nothing() {
    both(|e| {
        let out = e.get();
        assert!(out.contains("hdir 9.9.1"), "{out}");
        assert_eq!(
            (e.files(), e.version()),
            (ALL.map(String::from).to_vec(), "hdir 9.9.1".into())
        );
        // the entries that were there stay as they were written
        let dir = e.dir().display().to_string();
        assert_eq!(e.path(), format!("{KEPT};{dir}"));
        // and this very window finds it
        assert!(out.contains(&format!(r"FOUND {dir}\hdir.exe")), "{out}");
        assert!(out.contains(r"\shell\hdir.ps1"), "how to get h: {out}");

        e.page(".zip", None);
        let out = e.get();
        assert!(out.contains("already"), "{out}");
        assert_eq!(e.path(), format!("{KEPT};{dir}"));
    });
}

#[test]
fn a_rerun_updates_and_leaves_what_the_user_put_there() {
    both(|e| {
        e.get();
        fs::write(e.dir().join("mine.txt"), "mine").unwrap();
        e.release("9.9.2", "9.9.2");
        let out = e.get();
        assert!(out.contains("9.9.2"), "{out}");
        assert_eq!(e.version(), "hdir 9.9.2");
        let want = [
            "hdir-files.txt",
            "hdir-gui.exe",
            "hdir.exe",
            "mine.txt",
            "only-9.9.2.txt",
            r"shell\hdir.ps1",
        ];
        assert_eq!(e.files(), want);
        assert_eq!(e.path().matches("Programs").count(), 1);
    });
}

#[test]
fn a_running_hdir_is_neither_replaced_nor_removed() {
    both(|e| {
        e.get();
        e.release("9.9.2", "9.9.2");
        for exe in ["hdir.exe", "hdir-gui.exe"] {
            let mut running = Command::new(e.dir().join(exe)).spawn().unwrap();
            let outs = [e.get(), e.uninstall()];
            let _ = running.kill();
            let _ = running.wait();
            for out in outs {
                assert!(out.contains("FAILED") && out.contains("close it"), "{out}");
            }
            assert_eq!(
                (e.files(), e.version()),
                (ALL.map(String::from).to_vec(), "hdir 9.9.1".into())
            );
            assert!(e.path().contains("Programs"));
        }
    });
}

#[test]
fn a_zip_that_is_not_right_installs_nothing() {
    both(|e| {
        let nothing = |out: String, why: &str| {
            assert!(out.contains("FAILED") && out.contains(why), "{why}: {out}");
            assert!(!e.dir().exists() && e.path() == KEPT, "{why}");
        };
        e.page(".zip.sha256", Some(&[b'0'; 64]));
        nothing(e.get(), "sha256");
        e.page(".zip.sha256", Some(b"<html>"));
        nothing(e.get(), "sha256");
        // (the zip comes some minutes after the release)
        e.page(".zip.sha256", None);
        nothing(e.get(), "not there yet");
        e.release("9.9.2", "bad");
        nothing(e.get(), "9.9.1");
        e.page("/latest", Some(b"nightly"));
        nothing(e.get(), "latest");
    });
}

#[test]
fn a_bad_update_leaves_the_old_one() {
    both(|e| {
        e.get();
        e.release("9.9.3", "9.9.2");
        let out = e.get();
        assert!(out.contains("FAILED"), "{out}");
        assert_eq!(
            (e.files(), e.version()),
            (ALL.map(String::from).to_vec(), "hdir 9.9.1".into())
        );
    });
}

#[test]
fn a_folder_of_somebody_else_is_left_alone() {
    both(|e| {
        fs::create_dir_all(e.dir()).unwrap();
        fs::write(e.dir().join("hdir.exe"), "by hand").unwrap();
        for out in [e.get(), e.uninstall()] {
            assert!(out.contains("FAILED"), "{out}");
            assert_eq!(
                (e.files(), e.path()),
                (vec!["hdir.exe".to_string()], KEPT.into())
            );
        }
    });
}

#[test]
fn uninstall_takes_away_only_its_own() {
    both(|e| {
        e.get();
        // another program added itself meanwhile
        fs::write(e.base.join("path.txt"), format!(r"{};C:\Later", e.path())).unwrap();
        let out = e.uninstall();
        assert!(!out.contains("FAILED"), "{out}");
        assert!(!e.dir().exists());
        assert_eq!(e.path(), format!(r"{KEPT};C:\Later"));

        e.get();
        fs::write(e.dir().join(r"shell\mine.ps1"), "mine").unwrap();
        let out = e.uninstall();
        assert_eq!(e.files(), [r"shell\mine.ps1"], "{out}");
        assert!(e.uninstall().contains("FAILED"), "it is not installed");
    });
}

/// A list of files that somebody changed must not lead out of the folder.
#[test]
fn uninstall_never_leaves_its_folder() {
    both(|e| {
        e.get();
        let out_there = e.base.join(r"local\Programs\other.txt");
        fs::write(&out_there, "x").unwrap();
        let list = e.dir().join("hdir-files.txt");
        let text = fs::read_to_string(&list).unwrap();
        fs::write(
            &list,
            format!("{text}..\\other.txt\r\n{}\r\n", out_there.display()),
        )
        .unwrap();
        let out = e.uninstall();
        assert!(out.contains("Removed") && out_there.exists(), "{out}");
    });
}

#[test]
fn it_tells_when_another_hdir_comes_first() {
    both(|e| {
        let other = e.base.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("hdir.exe"), "").unwrap();
        let mut dirs = vec![other.clone()];
        dirs.extend(std::env::split_paths(&clean_path()));
        let path = std::env::join_paths(dirs).unwrap();
        let out = e.run_with(
            "Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\" | Invoke-Expression",
            |c| {
                c.env("PATH", &path)
                    .env("HDIR_GET_TEST_PATH", e.base.join("path.txt"))
                    .env("HDIR_LANG", "ko");
            },
        );
        assert!(
            out.contains(&format!(r"{}\hdir.exe", other.display())),
            "{out}"
        );
        assert!(out.contains("설치함"), "in Korean: {out}");
    });
}

/// 5.1 reads a file without a byte order mark in the code page of the system,
/// and `iex` takes one for a part of the first word: ASCII is right for both.
#[test]
fn the_script_is_ascii() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/get.ps1");
    assert!(fs::read(script).unwrap().is_ascii());
}

/// The user's PATH itself, on a computer that is thrown away after the run.
#[test]
fn the_real_path_keeps_its_kind() {
    if std::env::var_os("HDIR_HOSTED_WINDOWS_RUNNER").is_none() {
        eprintln!("skipped: only on the hosted runner");
        return;
    }
    let look = || {
        let out = powershell("pwsh")
            .args(["-Command", "$k = Get-Item HKCU:\\Environment; if ($k.GetValueNames() -contains 'Path') { \"$($k.GetValueKind('Path')) $($k.GetValue('Path', '', 'DoNotExpandEnvironmentNames'))\" }"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    for host in HOSTS {
        let e = env(host);
        let before = look();
        let get = "Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\" | Invoke-Expression";
        let out = e.run_with(get, |c| {
            c.env_remove("HDIR_GET_TEST_PATH");
        });
        let dir = e.dir().display().to_string();
        // (a PATH may end with a `;`: it does then, too)
        let want = match before.as_str() {
            "" => format!("ExpandString {dir}"),
            b if b.ends_with(';') => format!("{b}{dir};"),
            b => format!("{b};{dir}"),
        };
        assert_eq!(look(), want, "{out}");
        e.run_with("& ([scriptblock]::Create((Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\"))) -Uninstall", |c| {
            c.env_remove("HDIR_GET_TEST_PATH");
        });
        assert_eq!(look(), before);
    }
}

#[test]
fn two_at_the_same_time_do_not_mix() {
    both(|e| {
        for version in ["9.9.1", "9.9.2"] {
            e.release(version, version);
            std::thread::scope(|s| {
                for _ in 0..2 {
                    s.spawn(|| e.run_beside());
                }
            });
            // whoever was first: it is whole, and can be used
            assert!(e.get().contains("already"));
            assert_eq!(e.version(), format!("hdir {version}"));
        }
        assert!(e.uninstall().contains("Removed"));
        assert!(!e.dir().exists());
    });
}

/// Without the right to share it: nobody can move or delete it.
fn hold(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[test]
fn an_update_that_fails_half_way_puts_the_old_one_back() {
    both(|e| {
        e.get();
        e.release("9.9.2", "9.9.2");
        let list = fs::read(e.dir().join("hdir-files.txt")).unwrap();
        // (the last but one in the order of the names: both programs have moved)
        let held = hold(&e.dir().join("only-9.9.1.txt"));
        let out = e.get();
        drop(held);
        assert!(
            out.contains("FAILED") && out.contains("only-9.9.1.txt"),
            "{out}"
        );
        assert_eq!(
            (e.files(), e.version()),
            (ALL.map(String::from).to_vec(), "hdir 9.9.1".into())
        );
        assert_eq!(fs::read(e.dir().join("hdir-files.txt")).unwrap(), list);
        assert!(e.get().contains("Installed"));
        assert_eq!(e.version(), "hdir 9.9.2");
    });
}

/// Ctrl+C runs no `catch`, only `finally`.
#[test]
fn an_update_that_is_stopped_half_way_puts_the_old_one_back() {
    both(|e| {
        e.get();
        e.release("9.9.2", "9.9.2");
        let held = hold(&e.dir().join("only-9.9.1.txt"));
        let out = e.run(
            "$text = Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\"; \
             $p = [PowerShell]::Create().AddScript($text); $null = $p.BeginInvoke(); \
             $exe = \"$env:LOCALAPPDATA\\Programs\\hdir\\hdir.exe\"; \
             $end = (Get-Date).AddSeconds(60); \
             while ((Test-Path -LiteralPath $exe) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 20 }; \
             \"GONE $(-not (Test-Path -LiteralPath $exe))\"; $p.Stop(); \
             Remove-Variable text, p, exe, end",
        );
        drop(held);
        assert!(out.contains("GONE True"), "{out}");
        assert_eq!(
            (e.files(), e.version()),
            (ALL.map(String::from).to_vec(), "hdir 9.9.1".into()),
            "{out}"
        );
    });
}

#[test]
fn a_damaged_list_is_no_dead_end() {
    both(|e| {
        for text in ["", "# hdir 9.9.1\r\n"] {
            e.get();
            fs::write(e.dir().join("hdir-files.txt"), text).unwrap();
            e.release("9.9.2", "9.9.2");
            let out = e.get();
            assert!(out.contains("Installed"), "{out}");
            assert_eq!(e.version(), "hdir 9.9.2");
            fs::write(e.dir().join("hdir-files.txt"), text).unwrap();
            e.uninstall();
            assert_eq!(
                (e.path(), e.dir().join("hdir.exe").exists()),
                (KEPT.into(), false)
            );
            fs::remove_dir_all(e.dir()).unwrap();
            e.release("9.9.1", "9.9.1");
        }
    });
}

#[test]
fn an_uninstall_that_failed_can_be_repeated() {
    both(|e| {
        e.get();
        let file = e.base.join("path.txt");
        let mut mode = fs::metadata(&file).unwrap().permissions();
        mode.set_readonly(true);
        fs::set_permissions(&file, mode.clone()).unwrap();
        assert!(e.uninstall().contains("FAILED"));
        #[allow(clippy::permissions_set_readonly_false)] // (Windows)
        mode.set_readonly(false);
        fs::set_permissions(&file, mode).unwrap();
        let held = hold(&e.dir().join("only-9.9.1.txt"));
        let out = e.uninstall();
        drop(held);
        assert!(
            out.contains("FAILED") && out.contains("only-9.9.1.txt"),
            "{out}"
        );
        assert!(e.uninstall().contains("Removed"));
        assert_eq!((e.path(), e.dir().exists()), (KEPT.into(), false));

        // the folder was deleted by hand: its entry is still to go
        e.get();
        fs::remove_dir_all(e.dir()).unwrap();
        assert!(e.uninstall().contains("Removed"));
        assert_eq!(e.path(), KEPT);
    });
}

#[test]
fn a_read_only_program_is_not_called_running() {
    both(|e| {
        e.get();
        e.release("9.9.2", "9.9.2");
        let exe = e.dir().join("hdir.exe");
        let mut mode = fs::metadata(&exe).unwrap().permissions();
        mode.set_readonly(true);
        fs::set_permissions(&exe, mode.clone()).unwrap();
        let out = e.get();
        #[allow(clippy::permissions_set_readonly_false)] // (Windows)
        mode.set_readonly(false);
        fs::set_permissions(&exe, mode).unwrap();
        assert!(
            out.contains("FAILED") && !out.contains("running") && out.contains("hdir.exe"),
            "{out}"
        );
    });
}

#[test]
fn other_ways_to_write_the_entry_are_known() {
    both(|e| {
        let dir = e.dir().display().to_string();
        let file = e.base.join("path.txt");
        for entry in [
            format!("\"{dir}\""),
            dir.replace('\\', "/"),
            dir.replace(r"\Programs", r"\\Programs") + "\\",
            r"%LOCALAPPDATA%\Programs\HDIR".into(),
        ] {
            let text = format!(r"C:\First;{entry};C:\Last;");
            fs::write(&file, &text).unwrap();
            e.get();
            assert_eq!(e.path(), text);
            e.uninstall();
            assert_eq!(e.path(), r"C:\First;C:\Last;");
        }
        // one that ends with a `;` goes on doing so
        e.get();
        assert_eq!(e.path(), format!(r"C:\First;C:\Last;{dir};"));
    });
}

/// A run whose window was closed left its folder.
#[test]
fn what_a_killed_run_left_is_taken_away() {
    both(|e| {
        let left = e.base.join(r"local\Programs\.hdir-get-0123\new");
        // (`run` looks at what is left)
        for (run, want) in [
            (Env::get as fn(&Env) -> String, "Installed"),
            (Env::uninstall, "Removed"),
        ] {
            fs::create_dir_all(&left).unwrap();
            fs::write(left.join("hdir.exe"), "x").unwrap();
            assert!(run(&e).contains(want));
        }
    });
}

/// A 5.1 that a PowerShell 7 started may find that one's modules, and cannot
/// load them: no hint is worth an error after the installation.
#[test]
fn a_module_that_does_not_load_is_no_error() {
    both(|e| {
        let module = e.base.join(r"modules\Microsoft.PowerShell.Security");
        fs::create_dir_all(&module).unwrap();
        fs::write(
            module.join("Microsoft.PowerShell.Security.psd1"),
            "@{ ModuleVersion = '99.0'; PowerShellVersion = '99.0'; CmdletsToExport = 'Get-ExecutionPolicy' }",
        )
        .unwrap();
        let get = "Invoke-RestMethod \"$env:HDIR_GET_TEST_URL/get.ps1\" | Invoke-Expression";
        let out = e.run_with(get, |c| {
            c.env("PSModulePath", e.base.join("modules"))
                .env("HDIR_GET_TEST_PATH", e.base.join("path.txt"));
        });
        assert!(
            out.contains("Installed") && !out.contains("FAILED"),
            "{out}"
        );
    });
}
