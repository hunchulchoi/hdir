//! HDIR-506 with real programs: an old hdir starts the new version from its
//! record. This file is the test and also the new version: a copy of it, named
//! `hdir.exe`. (Hence no test harness.) The record is in the real cache folder
//! of the user, so it runs on a rented Windows machine alone.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let name = std::env::args_os().next().unwrap_or_default();
    let name = std::path::Path::new(&name).file_stem().unwrap().to_owned();
    if name == "hdir" || name == "hdir-gui" {
        new_version::main();
    }
    if std::env::var_os("HDIR_HOSTED_WINDOWS_RUNNER").is_none() {
        println!("hand_over: skipped, not a hosted runner");
        return;
    }
    old_version::hands_over();
    println!("hand_over: 1 passed; 0 failed");
}

#[cfg(windows)]
mod new_version {
    /// How it is to end, if not as usual.
    pub const CODE: &str = "HDIR_TEST_CODE";

    /// Does what the real one does at its end, and tells who it was.
    pub fn main() -> ! {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if args.first().is_some_and(|a| a == "--cwd-file") {
            let told = std::env::var(hdir::hand_over::VAR).unwrap_or_default();
            let here = std::env::current_dir().unwrap();
            let text = format!("새 버전 {told} {} {}", args.len(), here.display());
            std::fs::write(&args[1], text).unwrap();
        }
        let code = std::env::var(CODE).ok().and_then(|c| c.parse().ok());
        std::process::exit(code.unwrap_or(7));
    }
}

#[cfg(windows)]
mod old_version {
    use hdir::unpacked::{PROGRAMS, keep};
    use hdir::update::{Env, Version};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::time::{Duration, Instant};

    fn run(exe: &Path, args: &[&str], dir: &Path) -> Output {
        Command::new(exe)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Gone at the end, also at that of a failure.
    struct Record(PathBuf);

    impl Drop for Record {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// The new version answers. (The old one starts where its disk is slow.)
    fn new_one(exe: &Path, args: &[&str], dir: &Path) -> Output {
        let start = Instant::now();
        loop {
            let got = run(exe, args, dir);
            if got.status.code() == Some(7) {
                return got;
            }
            assert!(start.elapsed() < Duration::from_secs(120), "{got:?}");
        }
    }

    pub fn hands_over() {
        let t = tempfile::tempdir().unwrap();
        let (old, new) = (t.path().join("예전 hdir"), t.path().join("새 it's hdir"));
        for dir in [&old, &new] {
            std::fs::create_dir(dir).unwrap();
        }
        let exe = old.join("hdir.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_hdir"), &exe).unwrap();
        for name in PROGRAMS {
            std::fs::copy(std::env::current_exe().unwrap(), new.join(name)).unwrap();
        }
        let record = hdir::portable::record_beside(&Env::real().state.unwrap());
        assert!(!record.exists(), "{}", record.display());
        let _gone = Record(record.clone());
        let out = t.path().join("cwd 파일 'x'.txt");
        let args = ["--cwd-file", out.to_str().unwrap(), "예전 hdir"];

        // no record: the old one starts (and finds no terminal)
        assert_eq!(run(&exe, &args, t.path()).status.code(), Some(2));
        assert!(!out.exists());

        let sums = ["a".repeat(64), "b".repeat(64)];
        keep(&record, Version(99, 0, 0), &new, &sums).unwrap();
        let got = new_one(&exe, &args, t.path());
        assert!(got.stdout.is_empty() && got.stderr.is_empty(), "{got:?}");
        let told = std::fs::read_to_string(&out).unwrap();
        assert!(told.starts_with("새 버전 1 3 "), "{told}");
        let here = told.strip_prefix("새 버전 1 3 ").unwrap();
        assert!(
            hdir::platform::same_dir(Path::new(here), t.path()),
            "{told}"
        );

        // one that was itself started like this starts none
        std::fs::remove_file(&out).unwrap();
        let mut started = Command::new(&exe);
        started.args(args).env(hdir::hand_over::VAR, "1");
        let got = started.stdin(Stdio::null()).output().unwrap();
        assert_eq!(got.status.code(), Some(2), "{got:?}");
        assert!(!out.exists());

        // a new one that Windows cannot load (0xC0000135): the old one starts
        let mut broken = Command::new(&exe);
        let code = 0xC000_0135_u32.cast_signed().to_string();
        broken.args(args).env(super::new_version::CODE, code);
        let start = Instant::now();
        while !out.exists() {
            let got = broken.stdin(Stdio::null()).output().unwrap();
            assert_eq!(got.status.code(), Some(2), "{got:?}");
            assert!(start.elapsed() < Duration::from_secs(120), "not asked");
        }

        // asked about itself, it answers itself
        let version = run(&exe, &["--version"], t.path());
        let line = String::from_utf8(version.stdout).unwrap();
        assert_eq!(line.trim_end(), format!("hdir {}", hdir::VERSION));

        // the window: the same
        #[cfg(feature = "gui")]
        {
            let gui = old.join("hdir-gui.exe");
            std::fs::copy(env!("CARGO_BIN_EXE_hdir-gui"), &gui).unwrap();
            new_one(&gui, &args, t.path());
            let told = std::fs::read_to_string(&out).unwrap();
            assert!(told.starts_with("새 버전 1 3 "), "{told}");
        }

        // a file that is no program: the old one just starts
        std::fs::write(new.join("hdir.exe"), "no program").unwrap();
        keep(&record, Version(99, 0, 0), &new, &sums).unwrap();
        assert_eq!(run(&exe, &args, t.path()).status.code(), Some(2));
        // deleted: the old one is back
        // (a scanner may still look at it)
        let start = Instant::now();
        while std::fs::remove_dir_all(&new).is_err() && new.exists() {
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(run(&exe, &args, t.path()).status.code(), Some(2));
    }
}
