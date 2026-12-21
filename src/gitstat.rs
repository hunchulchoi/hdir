//! Git status badges for the panels (local folders only): the command is
//! built and its `-z` output parsed by pure functions; running it is one
//! small step with a timeout. See [`crate::fetcher`] for how the answer
//! reaches the screen.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::Duration;

use crate::fetcher::{Fetched, Provider};

/// How long one git process may take before it is killed.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// What git says about one entry of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    /// Changed in the work tree (not yet staged).
    Modified,
    /// Changes staged in the index.
    Staged,
    /// Renamed or copied (staged).
    Renamed,
    Untracked,
    /// Unmerged paths.
    Conflicted,
    Ignored,
    /// A folder with changes inside.
    Contains,
}

impl Badge {
    /// The one character shown in the row.
    pub fn marker(self) -> char {
        match self {
            Badge::Modified => 'M',
            Badge::Staged => '+',
            Badge::Renamed => 'R',
            Badge::Untracked => '?',
            Badge::Conflicted => '!',
            Badge::Ignored => '·',
            Badge::Contains => '●',
        }
    }
}

/// Arguments of the probe: is `dir` in a work tree, and where in it.
pub fn probe_args(dir: &Path) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(["rev-parse", "--is-inside-work-tree", "--show-prefix"].map(OsString::from));
    a
}

/// `-C dir` first. The folder is one argument (no shell reads it). A
/// repository's own config must not start programs: `core.fsmonitor` is
/// one that `git status` would run.
fn base_args(dir: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-c", "core.fsmonitor=false", "--no-optional-locks", "-C"]
        .map(OsString::from)
        .into();
    a.push(dir.as_os_str().to_owned());
    a
}

/// Arguments of the status of `dir` and what is below it.
pub fn status_args(dir: &Path) -> Vec<OsString> {
    let mut a = base_args(dir);
    a.extend(
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--ignored=matching",
            "--",
            ".",
        ]
        .map(OsString::from),
    );
    a
}

/// The path of the folder inside its work tree (`""` at the top, else
/// `sub/dir/`), or `None` when it is not in a work tree.
pub fn parse_probe(out: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(out);
    let mut lines = text.lines();
    if lines.next()? != "true" {
        return None;
    }
    Some(lines.next().unwrap_or("").to_string())
}

/// What `git status --porcelain=v1 -z --branch` said.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    /// Entry name (in the folder asked about) to its badge.
    pub badges: HashMap<OsString, Badge>,
}

/// Read the `-z` output for a folder at `prefix` (see [`parse_probe`]).
pub fn parse_status(out: &[u8], prefix: &str) -> Status {
    let mut st = Status::default();
    let mut records = out.split(|b| *b == 0);
    while let Some(r) = records.next() {
        if let Some(head) = r.strip_prefix(b"## ") {
            st.branch = parse_branch(head);
            continue;
        }
        if r.len() < 4 || r[2] != b' ' {
            continue;
        }
        let (x, y) = (r[0], r[1]);
        // a rename or copy is followed by the path it came from
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            records.next();
        }
        let Some(rest) = r[3..].strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let (name, deeper) = match rest.iter().position(|b| *b == b'/') {
            Some(i) => (&rest[..i], i + 1 < rest.len()),
            None => (rest, false),
        };
        let Some(badge) = classify(x, y) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = crate::platform::os_from_bytes(name.to_vec());
        if deeper {
            if badge != Badge::Ignored {
                st.badges.insert(key, Badge::Contains);
            }
        } else {
            st.badges.insert(key, badge);
        }
    }
    st
}

fn classify(x: u8, y: u8) -> Option<Badge> {
    Some(match (x, y) {
        (b'?', b'?') => Badge::Untracked,
        (b'!', b'!') => Badge::Ignored,
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Badge::Conflicted,
        (_, b' ') if matches!(x, b'R' | b'C') => Badge::Renamed,
        (_, b' ') => Badge::Staged,
        _ => Badge::Modified,
    })
}

/// The branch of a `## ` header: `main...origin/main [ahead 1]`,
/// `HEAD (no branch)`, `No commits yet on main`.
fn parse_branch(head: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(head);
    let head = head
        .strip_prefix("No commits yet on ")
        .or_else(|| head.strip_prefix("Initial commit on "))
        .unwrap_or(&head);
    let name = head.split("...").next()?.split(" (").next()?.trim();
    // `[ahead 1]` follows a branch without upstream only after a space
    let name = name.split(" [").next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Run `program` and take its output; `None` when it cannot start, fails,
/// or does not finish within `timeout` (then it is killed).
pub fn run_capture(program: &OsStr, args: &[OsString], timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    // read on a thread so a full pipe never stalls the exit
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    let end = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if std::time::Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().ok()?;
    status.filter(|s| s.success()).map(|_| out)
}

/// The badges of `dir`: nothing active when git is missing, `dir` is not in
/// a work tree, or git takes too long.
pub fn fetch(dir: &Path, _names: &[OsString]) -> Fetched<Badge> {
    let git = OsStr::new("git");
    let Some(prefix) = run_capture(git, &probe_args(dir), TIMEOUT).and_then(|o| parse_probe(&o))
    else {
        return Fetched::inactive();
    };
    let Some(out) = run_capture(git, &status_args(dir), TIMEOUT) else {
        return Fetched::inactive();
    };
    let st = parse_status(&out, &prefix);
    Fetched {
        notes: st.badges.into_iter().collect(),
        complete: true,
        active: true,
        label: st.branch,
    }
}

/// The provider for [`crate::fetcher::Fetcher`].
pub fn provider() -> Provider<Badge> {
    std::sync::Arc::new(fetch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    fn z(records: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        for r in records {
            v.extend_from_slice(r.as_bytes());
            v.push(0);
        }
        v
    }

    fn badge(st: &Status, name: &str) -> Option<Badge> {
        st.badges.get(&os(name)).copied()
    }

    #[test]
    fn markers() {
        assert_eq!(Badge::Modified.marker(), 'M');
        assert_eq!(Badge::Staged.marker(), '+');
        assert_eq!(Badge::Renamed.marker(), 'R');
        assert_eq!(Badge::Untracked.marker(), '?');
        assert_eq!(Badge::Conflicted.marker(), '!');
        assert_eq!(Badge::Ignored.marker(), '·');
        assert_eq!(Badge::Contains.marker(), '●');
    }

    #[test]
    fn the_status_command_is_limited_to_the_folder_and_safe() {
        let args = status_args(Path::new("/tmp/a b"));
        let s: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            s,
            [
                "-c",
                "core.fsmonitor=false",
                "--no-optional-locks",
                "-C",
                "/tmp/a b",
                "status",
                "--porcelain=v1",
                "-z",
                "--branch",
                "--ignored=matching",
                "--",
                "."
            ]
        );
    }

    #[test]
    fn odd_folder_names_are_one_argument_not_shell_text() {
        for name in [
            "/t/한글 폴더",
            "/t/it's \"q\"",
            "/t/a\nb",
            "/t/$(rm -rf x);`y`",
        ] {
            let a = probe_args(Path::new(name));
            assert!(a.contains(&os(name)), "{name}: {a:?}");
            let b = status_args(Path::new(name));
            assert_eq!(b.iter().filter(|x| **x == os(name)).count(), 1);
            let at = b.iter().position(|x| *x == os("-C")).unwrap();
            assert_eq!(b[at + 1], os(name));
        }
    }

    #[test]
    fn the_probe_gives_the_path_inside_the_work_tree() {
        assert_eq!(parse_probe(b"true\nsub/dir/\n"), Some("sub/dir/".into()));
        assert_eq!(parse_probe(b"true\n\n"), Some(String::new()));
        assert_eq!(parse_probe(b"true\n"), Some(String::new()));
        // inside the .git folder, or nothing at all
        assert_eq!(parse_probe(b"false\n\n"), None);
        assert_eq!(parse_probe(b""), None);
    }

    #[test]
    fn plain_states_are_told_apart() {
        let out = z(&[
            "## main...origin/main [ahead 1]",
            " M changed.txt",
            "M  staged.txt",
            "A  added.txt",
            "MM both.txt",
            " D gone.txt",
            "?? new.txt",
            "!! target/",
            "UU clash.txt",
            "AA clash2.txt",
            "DD clash3.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(badge(&st, "changed.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "staged.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "added.txt"), Some(Badge::Staged));
        assert_eq!(badge(&st, "both.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "gone.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "new.txt"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "target"), Some(Badge::Ignored));
        for n in ["clash.txt", "clash2.txt", "clash3.txt"] {
            assert_eq!(badge(&st, n), Some(Badge::Conflicted), "{n}");
        }
    }

    #[test]
    fn a_rename_takes_the_new_name_and_skips_the_old_one() {
        let out = z(&["## main", "R  new name.txt", "old name.txt", " M after.txt"]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "new name.txt"), Some(Badge::Renamed));
        assert_eq!(badge(&st, "old name.txt"), None);
        assert_eq!(badge(&st, "after.txt"), Some(Badge::Modified));
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn a_folder_with_changes_inside_is_marked_but_ignored_inside_is_not() {
        let out = z(&[
            "## main",
            " M src/a.rs",
            "?? src/deep/b.rs",
            "!! only/ignored/x.o",
            "?? fresh/",
            "!! build/",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "src"), Some(Badge::Contains));
        assert_eq!(badge(&st, "only"), None);
        assert_eq!(badge(&st, "fresh"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "build"), Some(Badge::Ignored));
    }

    #[test]
    fn paths_are_read_relative_to_the_folder() {
        let out = z(&[
            "## main",
            " M pkg/lib/a.rs",
            " M pkg/lib/inner/b.rs",
            " M pkg/other.rs",
        ]);
        let st = parse_status(&out, "pkg/lib/");
        assert_eq!(badge(&st, "a.rs"), Some(Badge::Modified));
        assert_eq!(badge(&st, "inner"), Some(Badge::Contains));
        assert_eq!(badge(&st, "other.rs"), None, "outside the folder");
        assert_eq!(st.badges.len(), 2);
    }

    #[test]
    fn spaces_newlines_and_hangul_survive() {
        let out = z(&[
            "## main",
            " M 한글 이름.txt",
            "?? line\nbreak",
            "?? it's \"q\".md",
            "R  새 이름.txt",
            "옛 이름.txt",
        ]);
        let st = parse_status(&out, "");
        assert_eq!(badge(&st, "한글 이름.txt"), Some(Badge::Modified));
        assert_eq!(badge(&st, "line\nbreak"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "it's \"q\".md"), Some(Badge::Untracked));
        assert_eq!(badge(&st, "새 이름.txt"), Some(Badge::Renamed));
        assert_eq!(st.badges.len(), 4);
    }

    #[test]
    fn the_branch_is_read_in_every_header_form() {
        for (head, want) in [
            ("## main", Some("main")),
            ("## feat/x...origin/feat/x [behind 2]", Some("feat/x")),
            ("## HEAD (no branch)", Some("HEAD")),
            ("## No commits yet on trunk", Some("trunk")),
            ("## Initial commit on old", Some("old")),
        ] {
            assert_eq!(
                parse_status(&z(&[head]), "").branch.as_deref(),
                want,
                "{head}"
            );
        }
        assert_eq!(parse_status(&z(&[" M a"]), "").branch, None);
    }

    #[test]
    fn empty_and_broken_output_is_nothing() {
        assert_eq!(parse_status(b"", ""), Status::default());
        assert_eq!(parse_status(b"\0\0x\0", ""), Status::default());
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_takes_too_long_is_killed() {
        let start = std::time::Instant::now();
        let out = run_capture(OsStr::new("sleep"), &[os("5")], Duration::from_millis(100));
        assert_eq!(out, None);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn output_and_failure_are_told_apart() {
        let ok = run_capture(OsStr::new("echo"), &[os("hi")], Duration::from_secs(5));
        assert_eq!(ok, Some(b"hi\n".to_vec()));
        assert_eq!(
            run_capture(OsStr::new("false"), &[], Duration::from_secs(5)),
            None
        );
        assert_eq!(
            run_capture(OsStr::new("/nonexistent/prog"), &[], Duration::from_secs(5)),
            None
        );
    }

    #[cfg(unix)]
    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_real_repository_is_read() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(d.join("tracked.txt"), "1").unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/in.txt"), "1").unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        std::fs::write(d.join("tracked.txt"), "2").unwrap();
        std::fs::write(d.join("sub/in.txt"), "2").unwrap();
        std::fs::write(d.join("new file.txt"), "x").unwrap();
        std::fs::write(d.join("debug.log"), "x").unwrap();
        let f = fetch(d, &[]);
        assert!(f.active && f.complete);
        assert_eq!(f.label.as_deref(), Some("main"));
        let get = |n: &str| f.notes.iter().find(|(k, _)| *k == os(n)).map(|(_, b)| *b);
        assert_eq!(get("tracked.txt"), Some(Badge::Modified));
        assert_eq!(get("new file.txt"), Some(Badge::Untracked));
        assert_eq!(get("debug.log"), Some(Badge::Ignored));
        assert_eq!(get("sub"), Some(Badge::Contains));
        // from inside the folder the paths are relative to it
        let g = fetch(&d.join("sub"), &[]);
        assert_eq!(
            g.notes,
            vec![(os("in.txt"), Badge::Modified)],
            "only what is below"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_outside_any_repository_has_no_badges() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let f = fetch(tmp.path(), &[]);
        assert!(!f.active);
        assert!(f.notes.is_empty());
    }
}
