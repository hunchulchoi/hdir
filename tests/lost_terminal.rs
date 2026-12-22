//! hdir when its terminal goes away (HDIR-264): the real binary on a real
//! pty. A terminal that is gone ends hdir, with or without a signal; a living
//! one never does.
//!
//! The waits are generous (gates run on busy machines): what is checked is
//! that hdir ends at all, against a bug that spins for hours.
#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tempfile::TempDir;

const LONG: Duration = Duration::from_secs(30);
/// On the screen once the first frame is drawn.
const DRAWN: &str = "zqmark";

/// One pty is opened and handed to its child at a time: a child spawned by
/// another test must not inherit this one's master, or closing ours would not
/// close the terminal.
static SPAWN: Mutex<()> = Mutex::new(());

/// A home of its own for one run.
struct Home(TempDir);

impl Home {
    fn new() -> Home {
        let t = tempfile::tempdir().unwrap();
        for d in ["work", "tmp", ".config/hdir", "data", "state", "cache"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        std::fs::write(t.path().join("work/zqmark"), "x").unwrap();
        std::fs::write(
            t.path().join(".config/hdir/config.toml"),
            "splash = false\nconfirm_quit = false\n",
        )
        .unwrap();
        Home(t)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.path().join(rel)
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.path(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn env(&self, cmd: &mut Command) {
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env("SHELL", "/bin/sh")
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("TMPDIR", self.path("tmp"))
            .current_dir(self.path("work"));
    }

    /// `hdir --cwd-file <cwd> work`
    fn hdir(&self, cwd_file: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hdir"));
        self.env(&mut cmd);
        cmd.arg("--cwd-file")
            .arg(self.path(cwd_file))
            .arg(self.path("work"));
        cmd
    }
}

/// A child on a pty of its own. Dropping it kills the child, so no test
/// leaves a spinning process behind.
struct Pty {
    child: Child,
    master: Option<File>,
    seen: Vec<u8>,
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn cloexec(fd: &OwnedFd) {
    // SAFETY: sets a flag on a descriptor this function borrows
    unsafe {
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }
}

/// Start `cmd` as the session leader of a new pty, which is its controlling
/// terminal. With `ignore_hup` no hangup signal can help it.
fn spawn(mut cmd: Command, ignore_hup: bool) -> Pty {
    let _one = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: out parameters for two descriptors and a size to read
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            // `*mut` on macOS, `*const` on Linux
            &raw mut size,
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: both were just opened and nothing else owns them
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    cloexec(&master);
    cloexec(&slave);
    // SAFETY: the master is ours; reads must not block the test
    unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
    }
    cmd.stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: only async-signal-safe calls between fork and exec
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let hup = if ignore_hup {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            libc::signal(libc::SIGHUP, hup);
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    // `cmd` holds the slave: gone with it, so the child's are the only ones
    drop(cmd);
    Pty {
        child,
        master: Some(File::from(master)),
        seen: Vec::new(),
    }
}

impl Pty {
    /// Take what the child wrote, for `time` (it must not block on a full
    /// pty).
    fn drain(&mut self, time: Duration) {
        let end = Instant::now() + time;
        loop {
            if let Some(m) = self.master.as_mut() {
                let mut buf = [0u8; 4096];
                while let Ok(n) = m.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    self.seen.extend_from_slice(&buf[..n]);
                }
            }
            if Instant::now() >= end {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for(&mut self, what: &str, done: impl Fn(&Pty) -> bool) {
        let end = Instant::now() + LONG;
        while !done(self) {
            assert!(
                Instant::now() < end,
                "no {what}; the terminal shows: {}",
                String::from_utf8_lossy(&self.seen)
            );
            self.drain(Duration::from_millis(20));
        }
    }

    fn wait_text(&mut self, text: &str) {
        self.wait_for(text, |p| String::from_utf8_lossy(&p.seen).contains(text));
    }

    fn drawn(mut self) -> Pty {
        self.wait_text(DRAWN);
        // into the main loop's wait for input
        self.drain(Duration::from_millis(300));
        self
    }

    fn send(&mut self, bytes: &[u8]) {
        let m = self.master.as_mut().expect("the terminal is open");
        m.write_all(bytes).unwrap();
    }

    /// The terminal goes away.
    fn close(&mut self) {
        self.master = None;
    }

    fn signal(&self, sig: libc::c_int) {
        // SAFETY: signals this test's own child, not yet waited for
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, sig);
        }
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    fn exit(&mut self) -> ExitStatus {
        let end = Instant::now() + LONG;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            assert!(Instant::now() < end, "hdir is still running");
            self.drain(Duration::from_millis(20));
        }
    }

    /// Ended by itself and through the normal end: code 0 and the cwd file.
    fn ended_cleanly(&mut self, home: &Home) {
        let st = self.exit();
        assert_eq!(st.code(), Some(0), "{st:?}");
        assert!(home.path("cwd").exists(), "the end was cut short");
    }
}

fn start(home: &Home, ignore_hup: bool) -> Pty {
    spawn(home.hdir("cwd"), ignore_hup).drawn()
}

#[test]
fn a_closed_terminal_ends_hdir_when_no_signal_helps() {
    let home = Home::new();
    let mut p = start(&home, true);
    p.close();
    p.ended_cleanly(&home);
}

#[test]
fn a_closed_terminal_ends_hdir_that_gets_the_hangup() {
    let home = Home::new();
    let mut p = start(&home, false);
    p.close();
    p.ended_cleanly(&home);
}

#[test]
fn a_terminal_closed_in_the_middle_of_input_ends_hdir() {
    let home = Home::new();
    let mut p = start(&home, true);
    for _ in 0..50 {
        p.send(b"\x1b[B\x1b[A\x1b[B\x1b[A");
        p.drain(Duration::ZERO);
    }
    p.send(b"\x1b[");
    p.close();
    p.ended_cleanly(&home);
}

#[test]
fn a_sigterm_to_hdir_whose_terminal_is_gone_ends_it() {
    let home = Home::new();
    let mut p = start(&home, true);
    // stopped, so that both are there when it runs again
    p.signal(libc::SIGSTOP);
    p.close();
    p.signal(libc::SIGTERM);
    p.signal(libc::SIGCONT);
    p.ended_cleanly(&home);
}

#[test]
fn a_sigterm_ends_hdir_that_waits_for_the_rest_of_a_key() {
    let home = Home::new();
    let mut p = start(&home, false);
    // half an arrow key: crossterm reads on, and blocks
    p.send(b"\x1b[");
    p.drain(Duration::from_millis(500));
    p.signal(libc::SIGTERM);
    p.ended_cleanly(&home);
}

#[test]
fn a_living_idle_terminal_is_not_taken_for_a_dead_one() {
    let home = Home::new();
    let mut p = start(&home, false);
    p.drain(Duration::from_secs(4));
    assert!(p.running(), "ended by itself on a living terminal");
    p.send(b"q");
    p.ended_cleanly(&home);
}

/// The read that waits for the rest of a key is no reason to end, and no
/// byte of it is lost.
#[test]
fn a_half_sent_key_on_a_living_terminal_is_waited_for() {
    let home = Home::new();
    let mut p = start(&home, false);
    p.send(b"\x1b[");
    p.drain(Duration::from_secs(4));
    assert!(p.running(), "ended by itself on a living terminal");
    // the rest of the arrow, then quit
    p.send(b"B");
    p.drain(Duration::from_millis(300));
    p.send(b"q");
    p.ended_cleanly(&home);
}

/// A message at the very end must not panic on a terminal that is gone.
#[test]
fn a_message_for_a_terminal_that_is_gone_does_not_panic() {
    let home = Home::new();
    let mut p = spawn(home.hdir("no-such-dir/cwd"), true).drawn();
    p.close();
    let st = p.exit();
    // 1: the cwd file could not be written; a panic is 101
    assert_eq!(st.code(), Some(1), "{st:?}");
}

/// Open the command line and run `cmd` in the shell.
fn shell_command(p: &mut Pty, cmd: &str) {
    p.send(b":");
    p.drain(Duration::from_millis(600));
    p.send(cmd.as_bytes());
    p.drain(Duration::from_millis(600));
    p.send(b"\r");
}

#[test]
fn a_terminal_closed_at_press_any_key_ends_hdir() {
    let home = Home::new();
    let mut p = start(&home, true);
    shell_command(&mut p, "true");
    p.wait_text("Press any key");
    p.drain(Duration::from_millis(300));
    p.close();
    p.ended_cleanly(&home);
}

#[test]
fn a_sigterm_at_press_any_key_ends_hdir() {
    let home = Home::new();
    let mut p = start(&home, false);
    shell_command(&mut p, "true");
    p.wait_text("Press any key");
    p.drain(Duration::from_millis(300));
    p.signal(libc::SIGTERM);
    p.ended_cleanly(&home);
}

/// An editor has the terminal and the main loop rightly stands still.
#[test]
fn hdir_waiting_for_an_editor_is_left_alone() {
    let home = Home::new();
    let editor = home.script(
        "editor.sh",
        &format!(
            "printf editor-is-on; sleep 5; : > '{}'",
            home.path("edited").display()
        ),
    );
    let mut cmd = home.hdir("cwd");
    cmd.env("EDITOR", editor);
    let mut p = spawn(cmd, false).drawn();
    // down from `..` to the file, F4
    p.send(b"\x1b[B");
    p.drain(Duration::from_millis(600));
    p.send(b"\x1bOS");
    p.wait_text("editor-is-on");
    p.wait_for("end of the editor", |_| home.path("edited").exists());
    p.drain(Duration::from_secs(1));
    assert!(p.running(), "ended while or after an editor ran");
    p.send(b"q");
    p.ended_cleanly(&home);
}

#[test]
fn a_terminal_closed_under_an_editor_ends_hdir_after_it() {
    let home = Home::new();
    let editor = home.script(
        "editor.sh",
        &format!(
            "printf editor-is-on; sleep 3; : > '{}'",
            home.path("edited").display()
        ),
    );
    let mut cmd = home.hdir("cwd");
    cmd.env("EDITOR", editor);
    let mut p = spawn(cmd, true).drawn();
    p.send(b"\x1b[B");
    p.drain(Duration::from_millis(600));
    p.send(b"\x1bOS");
    p.wait_text("editor-is-on");
    p.close();
    p.ended_cleanly(&home);
    assert!(
        home.path("edited").exists(),
        "the editor was not waited for"
    );
}

/// The session leader of [`a_dead_session_leader`]: not a test when run by
/// hand. It starts hdir on the terminal it was given and waits to be killed.
#[test]
fn session_leader_mode() {
    let Some(home) = std::env::var_os("HDIR_TEST_LEADER") else {
        return;
    };
    let home = PathBuf::from(home);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hdir"));
    cmd.arg("--cwd-file")
        .arg(home.join("cwd"))
        .arg(home.join("work"))
        .env_remove("HDIR_TEST_LEADER");
    let mut child = cmd.spawn().unwrap();
    std::fs::write(home.join("pid.part"), child.id().to_string()).unwrap();
    std::fs::rename(home.join("pid.part"), home.join("pid")).unwrap();
    std::thread::sleep(Duration::from_secs(120));
    // not reached when the test kills this process, as it does
    let _ = child.kill();
    let _ = child.wait();
}

/// A process that is not this test's child.
struct Stray(libc::pid_t);

impl Stray {
    fn running(&self) -> bool {
        // SAFETY: signal 0 only asks
        if unsafe { libc::kill(self.0, 0) } != 0 {
            return false;
        }
        // an unreaped zombie has ended (containers without a reaping init)
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.0));
        !stat.is_ok_and(|s| {
            s.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        if self.running() {
            // SAFETY: the pid of the hdir this test started, still running
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }
}

/// The reported case: a shell dies with its terminal, hdir stays behind
/// (macOS then revokes the descriptors).
#[test]
fn a_dead_session_leader_and_terminal_end_hdir() {
    let home = Home::new();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    home.env(&mut cmd);
    cmd.args(["--exact", "session_leader_mode", "--nocapture"])
        .env("HDIR_TEST_LEADER", home.0.path());
    let mut p = spawn(cmd, true);
    let pid_file = home.path("pid");
    // the guard first: nothing may fail while hdir is unguarded
    p.wait_for("pid of hdir", |_| pid_file.exists());
    let hdir = Stray(read_pid(&pid_file));
    let mut p = p.drawn();
    assert!(hdir.running());
    p.signal(libc::SIGKILL);
    p.exit();
    // Linux keeps a pty alive after its leader: the close ends it there
    p.close();
    let end = Instant::now() + LONG;
    while hdir.running() {
        assert!(Instant::now() < end, "hdir is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(home.path("cwd").exists(), "the end was cut short");
}

fn read_pid(p: &Path) -> libc::pid_t {
    let s = std::fs::read(p).unwrap();
    std::str::from_utf8(&s).unwrap().parse().unwrap()
}

/// The question whether the terminal can report keys is a wait inside
/// crossterm too, before the first frame.
#[test]
fn a_terminal_closed_during_the_keyboard_question_ends_hdir() {
    let home = Home::new();
    std::fs::write(
        home.path(".config/hdir/config.toml"),
        "splash = false\n[ui]\nkeyboard_enhancement = true\n",
    )
    .unwrap();
    let mut p = spawn(home.hdir("cwd"), true);
    // asked, and never answered
    p.wait_text("\x1b[?u");
    p.drain(Duration::from_millis(100));
    p.close();
    let st = p.exit();
    assert!(st.code().is_some_and(|c| c != 101), "{st:?}");
}

/// Nobody reads stderr any more: the messages of the end are lost, not a
/// panic that cuts the end short.
#[test]
fn a_message_nobody_can_read_does_not_panic() {
    let home = Home::new();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut cmd = home.hdir("no-such-dir/cwd");
    // over the pty's, which `spawn` sets: after its own set-up
    let writer_fd = writer.as_raw_fd();
    // SAFETY: dup2 is async-signal-safe; the pipe lives until after spawn
    unsafe {
        cmd.pre_exec(move || {
            libc::dup2(writer_fd, 2);
            Ok(())
        });
    }
    let mut p = spawn(cmd, false).drawn();
    p.send(b"q");
    let st = p.exit();
    assert_eq!(st.code(), Some(1), "{st:?}");
}
