//! The second ssh, which `ProxyJump` or a `ProxyCommand` starts for a jump
//! host (HDIR-518). The `BatchMode` of the first is not handed on to it: on
//! Windows it asked at the console, where nobody saw or answered it, and it
//! was left running when the first was ended.
//!
//! On unix it has no terminal to ask at in the window, and belongs to the
//! process group that is ended: nothing is done there.

use std::ffi::OsString;
use std::io::Read;
use std::process::Command;

use crate::git_push::{NOBODY, ask_nobody};

/// Is `argv` an ssh or scp of Windows that must not ask? Then what it starts
/// must not either, and is to end with it.
pub(crate) fn asks_nobody(argv: &[OsString]) -> bool {
    cfg!(windows) && argv.iter().any(|a| a == "BatchMode=yes")
}

/// Has the ssh of a jump host end where it would ask. A program of the user's
/// own (`SSH_ASKPASS`) is not used: each command logs in anew on Windows, and
/// each would open its window.
pub(crate) fn nor_ask(command: &mut Command, argv: &[OsString]) {
    if asks_nobody(argv) {
        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:/Windows".into());
        command.envs(ask_nobody(Some(&windows), false));
    }
}

/// What ssh writes on its stderr, without the lines about the program to ask
/// with that is not there: that is [`nor_ask`]'s doing.
pub(crate) fn without_our_words(said: &[u8]) -> Vec<u8> {
    let (mut words, mut kept) = (Words::default(), Vec::new());
    words.feed(said, &mut kept);
    words.end(&mut kept);
    kept
}

/// [`without_our_words`] while it is being written.
pub(crate) struct WithoutOurWords<R> {
    from: R,
    words: Words,
    ready: Vec<u8>,
    given: usize,
    over: bool,
}

impl<R: Read> WithoutOurWords<R> {
    pub(crate) fn new(from: R) -> Self {
        WithoutOurWords {
            from,
            words: Words::default(),
            ready: Vec::new(),
            given: 0,
            over: false,
        }
    }
}

impl<R: Read> Read for WithoutOurWords<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.given == self.ready.len() && !self.over && !out.is_empty() {
            self.ready.clear();
            self.given = 0;
            let mut buf = [0; 4096];
            match self.from.read(&mut buf)? {
                0 => {
                    self.over = true;
                    self.words.end(&mut self.ready);
                }
                n => self.words.feed(&buf[..n], &mut self.ready),
            }
        }
        let n = (&self.ready[self.given..]).read(out)?;
        self.given += n;
        Ok(n)
    }
}

/// ssh says it in two lines, or in one that names [`NOBODY`]. The first of
/// the two alone is of another program that is not there.
#[derive(Default)]
struct Words {
    /// A first line whose second is to come.
    first: Vec<u8>,
    /// The line being written, as long as it may still be one of ours.
    line: Vec<u8>,
    /// The line being written is none of ours, and is given as it comes.
    other: bool,
}

const FIRST: &[u8] = b"CreateProcessW failed";
const SECOND: &[u8] = b"ssh_askpass: ";

impl Words {
    fn feed(&mut self, bytes: &[u8], kept: &mut Vec<u8>) {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let ends = part.ends_with(b"\n");
            if self.other {
                kept.extend_from_slice(part);
            } else {
                self.line.extend_from_slice(part);
                let may_be = |ours: &[u8]| {
                    let n = ours.len().min(self.line.len());
                    ours[..n] == self.line[..n]
                };
                if ends {
                    self.line_is_whole(kept);
                } else if !may_be(FIRST) && !may_be(SECOND) {
                    self.other = true;
                    kept.append(&mut self.first);
                    kept.append(&mut self.line);
                }
            }
            if ends {
                self.other = false;
            }
        }
    }

    fn line_is_whole(&mut self, kept: &mut Vec<u8>) {
        let line = std::mem::take(&mut self.line);
        let names_nobody = || {
            let mut parts = line.windows(NOBODY.len());
            parts.any(|w| w == NOBODY.as_bytes())
        };
        if line.starts_with(SECOND) && (!self.first.is_empty() || names_nobody()) {
            self.first.clear();
            return;
        }
        kept.append(&mut self.first);
        if line.starts_with(FIRST) {
            self.first = line;
        } else {
            kept.extend(line);
        }
    }

    fn end(&mut self, kept: &mut Vec<u8>) {
        self.line_is_whole(kept);
        kept.append(&mut self.first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives `n` bytes at a time.
    struct Bits<'a>(&'a [u8], usize);

    impl Read for Bits<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.1.min(out.len());
            (&mut self.0).read(&mut out[..n])
        }
    }

    #[test]
    fn the_words_about_nobody_are_left_out_and_nothing_else() {
        let two = "CreateProcessW failed error:2\r\n\
            ssh_askpass: posix_spawnp: No such file or directory\r\n";
        let one = format!("ssh_askpass: exec(C:/Windows{NOBODY}): No such file or directory\n");
        let real = "Host key verification failed.\r\nConnection closed\r\n";
        // (a banner in EUC-KR)
        let banner = b"\xc7\xd1\xb1\xdb\n";
        let cases: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (format!("{two}{real}").into(), real.into()),
            (format!("{two}{two}{one}{real}").into(), real.into()),
            (
                [banner, two.as_bytes(), banner].concat(),
                [banner.as_slice(), banner].concat(),
            ),
            (two.trim_end().into(), Vec::new()),
            // a line of another's
            ("ssh_askpass: x\n".into(), "ssh_askpass: x\n".into()),
            (
                format!("CreateProcessW failed error:5\n{real}").into(),
                format!("CreateProcessW failed error:5\n{real}").into(),
            ),
            (
                format!("CreateProcessW failed error:5\n{two}").into(),
                "CreateProcessW failed error:5\n".into(),
            ),
            ("CreateProc".into(), "CreateProc".into()),
            (
                "a\n\nCreateProcessW failed".into(),
                "a\n\nCreateProcessW failed".into(),
            ),
            (Vec::new(), Vec::new()),
        ];
        for (said, want) in cases {
            let text = String::from_utf8_lossy(&said);
            assert_eq!(without_our_words(&said), want, "{text}");
            for n in [1, 2, 7, 5000] {
                let mut got = Vec::new();
                let mut read = WithoutOurWords::new(Bits(&said, n));
                read.read_to_end(&mut got).unwrap();
                assert_eq!(got, want, "{n} at a time: {text}");
            }
        }
    }

    #[test]
    fn a_line_that_is_not_ours_is_given_before_it_ends() {
        let (mut words, mut kept) = (Words::default(), Vec::new());
        words.feed(b"50% of", &mut kept);
        assert_eq!(kept, b"50% of");
        words.feed(b" it\nssh", &mut kept);
        assert_eq!(kept, b"50% of it\n");
        words.feed(b": no", &mut kept);
        assert_eq!(kept, b"50% of it\nssh: no");
    }

    #[test]
    fn only_a_command_that_must_not_ask_is_told_so() {
        let argv = |mode: &str| ["ssh", "-o", mode, "--", "far"].map(OsString::from);
        let told = |mode: &str| {
            let mut command = Command::new("ssh");
            nor_ask(&mut command, &argv(mode));
            command.get_envs().count()
        };
        assert_eq!(told("BatchMode=yes"), if cfg!(windows) { 2 } else { 0 });
        assert_eq!(told("ConnectTimeout=10"), 0);
    }

    /// With real processes in the place of the two ssh.
    #[cfg(windows)]
    mod windows {
        use super::super::*;
        use crate::session::{Cmd, OffConsoleCmd, SystemCmd};
        use crate::sftp::Sftp;
        use std::os::windows::fs::OpenOptionsExt;
        use std::path::{Path, PathBuf};
        use std::process::Stdio;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        const BATCH: &str = "BatchMode=yes";
        const LIMIT: Duration = Duration::from_secs(120);

        fn wait(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
            let start = Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(secs), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// The file that the second ssh has for itself as long as it runs.
        fn alone_with(held: &Path) -> std::io::Result<std::fs::File> {
            let mut open = std::fs::File::options();
            open.write(true).create(true).truncate(false).share_mode(0);
            open.open(held)
        }

        const NAME: &str =
            "jump_host::tests::windows::the_second_ssh_ends_with_the_first_that_is_killed";

        /// The roles are this same test, told by its arguments: a filter that
        /// fits no test is no matter.
        fn argv(role: &str, marks: &Path) -> Vec<OsString> {
            let mut argv = vec![std::env::current_exe().unwrap().into_os_string()];
            argv.extend(["--exact", NAME, BATCH].map(OsString::from));
            argv.push(format!("role={role}").into());
            argv.push(format!("marks={}", marks.display()).into());
            argv
        }

        fn told(name: &str) -> Option<String> {
            std::env::args().find_map(|a| a.strip_prefix(name).map(str::to_string))
        }

        // (one role is to leave a program running)
        #[expect(clippy::zombie_processes)]
        fn play(role: &str, marks: &Path) {
            let over = |mark: &str| marks.join(mark).exists() || !marks.exists();
            if role == "second" {
                let _held = alone_with(&marks.join("held")).unwrap();
                std::fs::write(marks.join("up"), "").unwrap();
                wait("the end", 300, || over("end"));
                let _ = std::fs::write(marks.join("lived"), "");
                return;
            }
            std::fs::write(marks.join("new"), std::process::id().to_string()).unwrap();
            std::fs::rename(marks.join("new"), marks.join("pid")).unwrap();
            wait("the word to go on", 60, || over("go"));
            let second = argv("second", marks);
            let mut child = Command::new(&second[0])
                .args(&second[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            wait("the second", 60, || over("up"));
            if role == "first" {
                let _ = child.wait();
            }
        }

        /// Lets the two end, also when the test fails.
        struct Marks(tempfile::TempDir);

        impl Marks {
            fn new() -> Marks {
                Marks(tempfile::tempdir().unwrap())
            }
            fn at(&self, name: &str) -> PathBuf {
                self.0.path().join(name)
            }
            fn mark(&self, name: &str) {
                std::fs::write(self.at(name), "").unwrap();
            }
            /// The first starts the second once it is listed with its job.
            fn go(&self) {
                wait("the first is up", 60, || self.at("pid").exists());
                let pid = std::fs::read_to_string(self.at("pid")).unwrap();
                let pid = pid.parse().unwrap();
                wait("the first has a job", 60, || {
                    crate::preview_hook::job::holds(pid)
                });
                self.mark("go");
            }
            fn up(&self) {
                wait("the second is up", 60, || self.at("up").exists());
                assert!(alone_with(&self.at("held")).is_err(), "it runs");
            }
            fn gone(&self) {
                let held = self.at("held");
                wait("the second stays", 60, || alone_with(&held).is_ok());
                assert!(!self.at("lived").exists(), "it was killed");
            }
            /// It goes on until it is told to end.
            fn stays(&self) {
                self.up();
                self.mark("end");
                wait("the second is gone", 60, || self.at("lived").exists());
            }
        }

        impl Drop for Marks {
            fn drop(&mut self) {
                for name in ["go", "end"] {
                    let _ = std::fs::write(self.at(name), "");
                }
                // the folder goes after this: not before the second has seen it
                let start = Instant::now();
                while alone_with(&self.at("held")).is_err()
                    && start.elapsed() < Duration::from_secs(10)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        #[test]
        fn the_second_ssh_ends_with_the_first_that_is_killed() {
            if let Some(role) = told("role=") {
                return play(&role, Path::new(&told("marks=").unwrap()));
            }
            // a command that is cancelled
            let m = Marks::new();
            let cancel = AtomicBool::new(false);
            let first = argv("first", m.0.path());
            let run = || SystemCmd.run_cancellable_within(&first, LIMIT, &cancel);
            std::thread::scope(|s| {
                let run = s.spawn(run);
                m.go();
                m.up();
                cancel.store(true, Ordering::SeqCst);
                assert_eq!(run.join().unwrap().code, None);
            });
            m.gone();

            // a stream that is stopped
            let m = Marks::new();
            let stream = SystemCmd.spawn_stream(&argv("first", m.0.path())).unwrap();
            m.go();
            m.up();
            stream.handle.kill();
            m.gone();
        }

        /// The PowerShell that asks the index is no ssh: it has a job as well,
        /// so that it ends when hdir is gone.
        #[test]
        fn a_stream_off_the_console_ends_with_all_it_started() {
            let m = Marks::new();
            let mut plain = argv("first", m.0.path());
            plain.retain(|a| a != BATCH);
            let stream = OffConsoleCmd.spawn_stream(&plain).unwrap();
            // (this waits until it is listed with its job)
            m.go();
            m.up();
            stream.handle.kill();
            m.gone();
        }

        #[test]
        fn what_a_first_leaves_that_ends_by_itself_goes_on() {
            let m = Marks::new();
            let leaves = argv("leaves", m.0.path());
            std::thread::scope(|s| {
                let run = s.spawn(|| SystemCmd.run_detaching(&leaves));
                m.go();
                assert_eq!(run.join().unwrap().code, Some(0));
            });
            m.stays();

            let m = Marks::new();
            let stream = SystemCmd.spawn_stream(&argv("leaves", m.0.path())).unwrap();
            m.go();
            assert_eq!(stream.handle.wait(), Some(0));
            drop(stream);
            m.stays();
        }

        /// A batch file in the place of ssh tells what it was given and says
        /// what ssh does.
        #[test]
        fn all_three_ways_to_start_it_ask_nobody_and_leave_the_words_out() {
            let dir = tempfile::tempdir().unwrap();
            let ssh = dir.path().join("says.cmd");
            let text = "@echo off\r\n\
                >&2 echo CreateProcessW failed error:2\r\n\
                >&2 echo ssh_askpass: posix_spawnp: No such file or directory\r\n\
                >&2 echo the reason [%SSH_ASKPASS_REQUIRE%] [%SSH_ASKPASS%]\r\n";
            std::fs::write(&ssh, text).unwrap();
            let command = |argv: &[OsString]| {
                let out = SystemCmd.run(argv);
                String::from_utf8_lossy(&out.stderr).into_owned()
            };
            let stream = |argv: &[OsString]| {
                let mut stream = SystemCmd.spawn_stream(argv).unwrap();
                let mut said = Vec::new();
                stream.stderr.read_to_end(&mut said).unwrap();
                stream.handle.wait();
                String::from_utf8_lossy(&said).into_owned()
            };
            let sftp = |argv: &[OsString]| match Sftp::start(argv, LIMIT) {
                Err(why) => why.message(),
                Ok(_) => panic!("it speaks no SFTP"),
            };
            for run in [&command as &dyn Fn(&[OsString]) -> String, &stream, &sftp] {
                let said = run(&[ssh.clone().into(), BATCH.into()]);
                assert!(said.contains("the reason [force] ["), "{said}");
                assert!(said.contains(&format!("{NOBODY}]")), "{said}");
                assert!(!said.contains("ssh_askpass"), "{said}");
                assert!(!said.contains("CreateProcessW"), "{said}");
                // who may ask is left as it is
                let said = run(&[ssh.clone().into()]);
                assert!(said.contains("the reason ["), "{said}");
                assert!(!said.contains(NOBODY), "{said}");
                assert!(said.contains("ssh_askpass"), "{said}");
            }
        }
    }
}
