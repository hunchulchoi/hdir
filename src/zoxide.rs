//! Optional zoxide support: its database as one more source of folders for
//! the folder jump (read with `zoxide query --list --score`), and, only when
//! the user turns it on, telling it about the folders hdir sees (`zoxide add`).
//!
//! The pieces are apart on purpose: the command lines ([`query_argv`],
//! [`add_argv`]), the program lookup ([`locate`]), the output reader
//! ([`parse_list`]) are pure and tested; running is behind [`Runner`], so
//! tests never start the real program (the user's database is theirs).
//!
//! Running rules: no shell, the program found by an absolute path from the
//! `PATH` folders (an empty or relative entry is the current folder: skipped,
//! so a `zoxide` planted in the folder hdir is in never runs), on Windows only
//! a real `zoxide.exe` (never a `.bat`/`.cmd`, whose arguments go through
//! `cmd.exe`). Everything is blocking: call it from a worker thread.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long zoxide may take before it is given up on.
pub const TIME_LIMIT: Duration = Duration::from_secs(3);

/// The most rows taken from its answer (a database is far smaller: its own
/// ageing keeps it about 10,000 folders at most).
pub const MAX_ROWS: usize = 20_000;

/// The most bytes of its answer that are parsed (the whole answer is read,
/// then cut here).
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// One folder zoxide knows, with its score (zoxide's own scale).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub path: PathBuf,
    pub score: f64,
}

/// Why there are no rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// zoxide is not installed (or turned off).
    Missing,
    /// It ran and failed, or was stopped: the first line of what it said.
    Failed(String),
}

/// `query --list --score --all`: every folder, best first, with its score.
/// `--all` matters: without it zoxide checks each folder and deletes the rows
/// of those missing right now (an unplugged disk) from the user's database.
/// With it reading adds and removes nothing.
pub fn query_argv() -> Vec<OsString> {
    ["query", "--list", "--score", "--all"]
        .map(OsString::from)
        .to_vec()
}

/// `add -- <path>`: the path is one argument, after `--` so a name that
/// starts with `-` is not an option.
pub fn add_argv(path: &Path) -> Vec<OsString> {
    vec!["add".into(), "--".into(), path.as_os_str().to_os_string()]
}

/// Whether `s` is an absolute path on any system (so a Windows path is read
/// the same on a test machine that is not Windows).
fn looks_absolute(s: &[u8]) -> bool {
    matches!(s, [b'/' | b'\\', ..])
        || matches!(s, [d, b':', b'/' | b'\\', ..] if d.is_ascii_alphabetic())
}

/// The rows of `query --list --score`: `   12.0 /path` per line (CRLF
/// tolerated, bytes that are not UTF-8 kept on unix, lines that do not read
/// as `score path` skipped).
pub fn parse_list(bytes: &[u8]) -> Vec<Row> {
    let mut rows = Vec::new();
    for line in bytes.split(|b| *b == b'\n') {
        if rows.len() >= MAX_ROWS {
            break;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let start = line.iter().position(|b| *b != b' ').unwrap_or(line.len());
        let line = &line[start..];
        let Some(gap) = line.iter().position(|b| *b == b' ') else {
            continue;
        };
        let (score, path) = (&line[..gap], &line[gap + 1..]);
        let score = std::str::from_utf8(score)
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 0.0);
        if let Some(score) = score
            && looks_absolute(path)
        {
            rows.push(Row {
                path: PathBuf::from(crate::platform::os_from_bytes(path.to_vec())),
                score,
            });
        }
    }
    rows
}

/// Where the program is: the first of the absolute `PATH` folders that holds
/// it. `windows`: the file is `zoxide.exe` (only that).
pub fn locate(
    path_var: Option<&OsStr>,
    windows: bool,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let name = if windows { "zoxide.exe" } else { "zoxide" };
    std::env::split_paths(path_var?)
        .filter(|dir| looks_absolute(dir.to_string_lossy().as_bytes()))
        .map(|dir| dir.join(name))
        .find(|candidate| is_file(candidate))
}

/// What running a command gave.
pub type Output = crate::session::CmdOutput;

/// `Ok` when zoxide ran and succeeded; else why not.
fn check(out: &Output) -> Result<(), Failure> {
    match out.code {
        Some(0) => Ok(()),
        code => {
            let said = crate::session::first_line(&out.stderr, "");
            Err(Failure::Failed(if !said.is_empty() {
                said
            } else {
                match code {
                    Some(c) => crate::tr!("종료 코드 {c}", "exit code {c}"),
                    None => crate::tr!("중단됨", "stopped"),
                }
            }))
        }
    }
}

fn argv_of(program: &Path, args: Vec<OsString>) -> Vec<OsString> {
    std::iter::once(program.as_os_str().to_os_string())
        .chain(args)
        .collect()
}

/// The rows from running `program` through `exec` (which runs an argv).
pub fn list_with(
    program: Option<&Path>,
    exec: &dyn Fn(&[OsString]) -> Output,
) -> Result<Vec<Row>, Failure> {
    let program = program.ok_or(Failure::Missing)?;
    let out = exec(&argv_of(program, query_argv()));
    check(&out)?;
    // only the first part is read (the rows are best first)
    let mut text = &out.stdout[..out.stdout.len().min(MAX_OUTPUT)];
    if text.len() < out.stdout.len() {
        // not a half row at the cut
        let whole = text.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        text = &text[..whole];
    }
    Ok(parse_list(text))
}

/// Tell zoxide about `path` through `exec`.
pub fn add_with(
    program: Option<&Path>,
    path: &Path,
    exec: &dyn Fn(&[OsString]) -> Output,
) -> Result<(), Failure> {
    let program = program.ok_or(Failure::Missing)?;
    check(&exec(&argv_of(program, add_argv(path))))
}

/// Runs zoxide; replaceable. Blocking.
pub trait Runner: Send + Sync {
    fn list(&self) -> Result<Vec<Row>, Failure>;
    fn add(&self, path: &Path) -> Result<(), Failure>;
}

/// zoxide is off: it is never looked for or run. The default of an `App`
/// (so a test never touches the machine's database); `main` sets [`System`].
pub struct Disabled;

impl Runner for Disabled {
    fn list(&self) -> Result<Vec<Row>, Failure> {
        Err(Failure::Missing)
    }
    fn add(&self, _path: &Path) -> Result<(), Failure> {
        Ok(())
    }
}

/// The real program, found on `PATH` each time (it may be installed while
/// hdir runs).
pub struct System;

/// An existing file (and, on unix, one that can be run).
fn is_runnable_file(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn run_real(argv: &[OsString]) -> Output {
    run_within(argv, TIME_LIMIT)
}

/// Run `argv` for at most `limit`. Its own process group is killed at the
/// limit (unix), so a wrapper script's children cannot keep the output open;
/// Windows reads through files, so no pipe is waited on.
fn run_within(argv: &[OsString], limit: Duration) -> Output {
    let never = std::sync::atomic::AtomicBool::new(false);
    crate::session::run_cancellable(argv, limit, &never)
}

fn program() -> Option<PathBuf> {
    locate(
        std::env::var_os("PATH").as_deref(),
        cfg!(windows),
        &is_runnable_file,
    )
}

impl Runner for System {
    fn list(&self) -> Result<Vec<Row>, Failure> {
        list_with(program().as_deref(), &run_real)
    }
    fn add(&self, path: &Path) -> Result<(), Failure> {
        add_with(program().as_deref(), path, &run_real)
    }
}

#[cfg(test)]
pub use fake::Fake;

#[cfg(test)]
mod fake {
    use super::*;
    use std::sync::Mutex;

    /// A zoxide that answers what it was given and notes what it was asked.
    pub struct Fake {
        pub rows: Mutex<Result<Vec<Row>, Failure>>,
        pub added: Mutex<Vec<PathBuf>>,
        pub listed: Mutex<usize>,
        pub delay: Duration,
    }

    impl Fake {
        pub fn new(rows: Result<Vec<Row>, Failure>) -> std::sync::Arc<Fake> {
            std::sync::Arc::new(Fake {
                rows: Mutex::new(rows),
                added: Mutex::new(Vec::new()),
                listed: Mutex::new(0),
                delay: Duration::ZERO,
            })
        }
    }

    impl Runner for Fake {
        fn list(&self) -> Result<Vec<Row>, Failure> {
            *self.listed.lock().unwrap() += 1;
            std::thread::sleep(self.delay);
            self.rows.lock().unwrap().clone()
        }
        fn add(&self, path: &Path) -> Result<(), Failure> {
            self.added.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn row(p: &str, s: f64) -> Row {
        Row {
            path: PathBuf::from(p),
            score: s,
        }
    }

    #[test]
    fn zoxide_the_query_is_list_with_scores_and_all_so_it_removes_nothing() {
        // without --all zoxide deletes the rows of folders missing right now
        // from its own database (an unplugged disk): reading must not do that
        assert_eq!(query_argv(), os(&["query", "--list", "--score", "--all"]));
    }

    /// The real program against a database in a temporary folder, only when
    /// zoxide is installed. The data folder is set on the child alone.
    #[test]
    fn zoxide_the_real_query_keeps_rows_of_folders_that_are_gone() {
        let Some(program) = locate(
            std::env::var_os("PATH").as_deref(),
            cfg!(windows),
            &is_runnable_file,
        ) else {
            return;
        };
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let (kept, gone) = (work.path().join("kept"), work.path().join("gone"));
        std::fs::create_dir(&kept).unwrap();
        std::fs::create_dir(&gone).unwrap();
        let zo = |args: Vec<OsString>| {
            std::process::Command::new(&program)
                .args(args)
                .env("_ZO_DATA_DIR", data.path())
                .env_remove("_ZO_EXCLUDE_DIRS")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        };
        assert!(zo(add_argv(&kept)).status.success());
        assert!(zo(add_argv(&gone)).status.success());
        std::fs::remove_dir(&gone).unwrap();
        for _ in 0..2 {
            let out = zo(query_argv());
            assert!(out.status.success());
            let paths: Vec<PathBuf> = parse_list(&out.stdout)
                .into_iter()
                .map(|r| r.path)
                .collect();
            assert!(paths.iter().any(|p| p.ends_with("gone")), "{paths:?}");
            assert!(paths.iter().any(|p| p.ends_with("kept")), "{paths:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn zoxide_the_time_limit_covers_a_wrapper_scripts_children_too() {
        let start = std::time::Instant::now();
        let argv: Vec<OsString> = vec!["sh".into(), "-c".into(), "sleep 6 & sleep 6".into()];
        let out = run_within(&argv, Duration::from_millis(200));
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(out.code, None);
    }

    #[cfg(unix)]
    #[test]
    fn zoxide_the_real_runner_stops_a_program_at_the_time_limit() {
        let start = std::time::Instant::now();
        let out = run_real(&os(&["sleep", "30"]));
        let took = start.elapsed();
        assert_eq!(out.code, None);
        assert!(took >= TIME_LIMIT, "{took:?}");
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    #[test]
    fn zoxide_only_the_first_part_of_a_huge_answer_is_read() {
        let line = format!("   1.0 /{}\n", "d".repeat(1000));
        let text = line.repeat(MAX_OUTPUT / 1000 + 1500);
        let exec = |_: &[OsString]| done(0, text.as_bytes());
        let rows = list_with(Some(Path::new("/z")), &exec).unwrap();
        assert!(
            !rows.is_empty() && rows.len() < MAX_OUTPUT / 1000,
            "{}",
            rows.len()
        );
    }

    #[test]
    fn zoxide_add_passes_the_path_as_one_argument_after_double_dash() {
        for name in [
            "/a b/한글 폴더",
            "/it's \"q\"",
            "-rf",
            "/x;rm -rf ~",
            "/new\nline",
            "/$(id)",
        ] {
            let argv = add_argv(Path::new(name));
            assert_eq!(argv.len(), 3, "{name}");
            assert_eq!(argv[..2], os(&["add", "--"])[..]);
            assert_eq!(argv[2], OsString::from(name), "verbatim, no quoting");
        }
    }

    /// What `zoxide 0.11` printed for three folders (`{:>6.1} {path}`).
    const SAMPLE: &[u8] = b"  12.0 /usr\n   4.0 /tmp\n 100.5 /Users/a b/\xed\x95\x9c\xea\xb8\x80\n";

    #[test]
    fn zoxide_reads_score_and_path_as_printed() {
        assert_eq!(
            parse_list(SAMPLE),
            [
                row("/usr", 12.0),
                row("/tmp", 4.0),
                row("/Users/a b/한글", 100.5)
            ]
        );
    }

    #[test]
    fn zoxide_reads_crlf_and_windows_paths_on_any_system() {
        let out = parse_list(b"  12.0 C:\\Users\\Docker\\work space\r\n   3.0 D:/data\r\n");
        assert_eq!(
            out,
            [
                row("C:\\Users\\Docker\\work space", 12.0),
                row("D:/data", 3.0)
            ]
        );
        // a UNC path
        assert_eq!(
            parse_list(b"   1.0 \\\\srv\\share\\x\r\n"),
            [row("\\\\srv\\share\\x", 1.0)]
        );
    }

    #[test]
    fn zoxide_skips_what_is_not_a_score_and_an_absolute_path() {
        let text: &[u8] =
            b"\n   \nnot a row\n  x1.0 /a\n  -2.0 /neg\n   NaN /nan\n   inf /inf\n   \
              5.0 relative/dir\n   5.0 \n   6.0 /ok\n";
        assert_eq!(parse_list(text), [row("/ok", 6.0)]);
        assert!(parse_list(b"").is_empty());
        assert!(parse_list(b"\xff\xfe garbage \x00").is_empty());
    }

    #[test]
    fn zoxide_a_path_keeps_inner_spaces_and_leading_space_of_the_name() {
        // one separator space after the score, the rest is the path as is
        assert_eq!(parse_list(b"  1.0 /a  b \n"), [row("/a  b ", 1.0)]);
    }

    #[cfg(unix)]
    #[test]
    fn zoxide_a_path_that_is_not_utf8_is_kept_byte_for_byte_on_unix() {
        use std::os::unix::ffi::OsStrExt;
        let got = parse_list(b"  1.0 /bad\xff\xfe/x\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path.as_os_str().as_bytes(), b"/bad\xff\xfe/x");
    }

    #[test]
    fn zoxide_a_huge_answer_is_cut_at_the_row_limit() {
        let mut text = Vec::new();
        for i in 0..MAX_ROWS + 50 {
            text.extend_from_slice(format!("   1.0 /d{i}\n").as_bytes());
        }
        assert_eq!(parse_list(&text).len(), MAX_ROWS);
    }

    fn joined(dirs: &[&str]) -> OsString {
        std::env::join_paths(dirs.iter().map(PathBuf::from)).unwrap()
    }

    #[test]
    fn zoxide_the_program_is_the_first_absolute_path_folder_that_has_it() {
        let var = joined(&["/opt/a", "/opt/b", "/opt/c"]);
        let has = |p: &Path| p == Path::new("/opt/b/zoxide") || p == Path::new("/opt/c/zoxide");
        assert_eq!(
            locate(Some(&var), false, &has),
            Some(PathBuf::from("/opt/b/zoxide"))
        );
        let none = |_: &Path| false;
        assert_eq!(locate(Some(&var), false, &none), None);
        assert_eq!(locate(None, false, &has), None);
    }

    #[test]
    fn zoxide_a_relative_or_empty_path_entry_is_never_searched() {
        // an empty entry and "." mean the current folder
        let var = joined(&["", ".", "bin", "/opt/ok"]);
        let seen = RefCell::new(Vec::new());
        let has = |p: &Path| {
            seen.borrow_mut().push(p.to_path_buf());
            p == Path::new("/opt/ok/zoxide")
        };
        assert_eq!(
            locate(Some(&var), false, &has),
            Some(PathBuf::from("/opt/ok/zoxide"))
        );
        assert_eq!(seen.into_inner(), [PathBuf::from("/opt/ok/zoxide")]);
    }

    #[test]
    fn zoxide_on_windows_only_the_exe_is_taken_never_a_script() {
        let var = joined(&["/opt/a", "/opt/b"]);
        let seen = RefCell::new(Vec::new());
        let has = |p: &Path| {
            seen.borrow_mut().push(p.to_path_buf());
            p == Path::new("/opt/b/zoxide.exe")
        };
        assert_eq!(
            locate(Some(&var), true, &has),
            Some(PathBuf::from("/opt/b/zoxide.exe"))
        );
        let names: Vec<_> = seen
            .into_inner()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| n == "zoxide.exe"), "{names:?}");
    }

    fn done(code: i32, stdout: &[u8]) -> Output {
        Output {
            code: Some(code),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn zoxide_list_runs_the_found_program_with_the_query_argv() {
        let log = RefCell::new(Vec::new());
        let exec = |argv: &[OsString]| {
            log.borrow_mut().push(argv.to_vec());
            done(0, SAMPLE)
        };
        let rows = list_with(Some(Path::new("/opt/zoxide")), &exec).unwrap();
        assert_eq!(rows.len(), 3);
        let mut want = vec![OsString::from("/opt/zoxide")];
        want.extend(query_argv());
        assert_eq!(log.into_inner(), [want]);
    }

    #[test]
    fn zoxide_not_installed_is_missing_and_runs_nothing() {
        let exec = |_: &[OsString]| -> Output { panic!("must not run") };
        assert_eq!(list_with(None, &exec), Err(Failure::Missing));
        assert_eq!(
            add_with(None, Path::new("/a"), &exec),
            Err(Failure::Missing)
        );
    }

    #[test]
    fn zoxide_a_failure_carries_the_first_line_of_what_it_said() {
        let exec = |_: &[OsString]| Output {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"\nzoxide: error: database is locked\nmore\n".to_vec(),
        };
        assert_eq!(
            list_with(Some(Path::new("/z")), &exec),
            Err(Failure::Failed("zoxide: error: database is locked".into()))
        );
        // killed on the time limit: no exit code
        let slow = |_: &[OsString]| Output {
            code: None,
            stdout: Vec::new(),
            stderr: b"timed out".to_vec(),
        };
        assert_eq!(
            list_with(Some(Path::new("/z")), &slow),
            Err(Failure::Failed("timed out".into()))
        );
        // a failure with nothing said still says something
        let mute = |_: &[OsString]| done(3, b"");
        let Err(Failure::Failed(m)) = list_with(Some(Path::new("/z")), &mute) else {
            panic!("expected a failure");
        };
        assert!(!m.is_empty());
    }

    #[test]
    fn zoxide_add_runs_add_with_the_path_as_one_argument() {
        let log = RefCell::new(Vec::new());
        let exec = |argv: &[OsString]| {
            log.borrow_mut().push(argv.to_vec());
            done(0, b"")
        };
        add_with(
            Some(Path::new("/opt/zoxide")),
            Path::new("/a b/한글"),
            &exec,
        )
        .unwrap();
        assert_eq!(
            log.into_inner(),
            [os(&["/opt/zoxide", "add", "--", "/a b/한글"])]
        );
        let bad = |_: &[OsString]| done(1, b"");
        assert!(add_with(Some(Path::new("/z")), Path::new("/a"), &bad).is_err());
    }

    #[test]
    fn zoxide_the_disabled_runner_finds_nothing_and_adds_nothing() {
        assert_eq!(Disabled.list(), Err(Failure::Missing));
        assert_eq!(Disabled.add(Path::new("/a")), Ok(()));
    }
}
