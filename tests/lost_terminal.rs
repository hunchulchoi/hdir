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
            .env("HDIR_NO_UPDATE_CHECK", "1")
            .env("HDIR_NO_PACKAGES", "1")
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

#[test]
fn hdir_is_started_without_package_managers() {
    let home = Home::new();
    let cmd = home.hdir("cwd");
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "HDIR_NO_PACKAGES" && v.is_some_and(|v| !v.is_empty()))
    );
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
            // what runs the tests in the background (`sh -c '… &'`) hands an
            // ignored SIGINT down, and hdir would keep it so
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::setsid();
            // 1, not 0: a test may have put something else on stdin
            if libc::ioctl(1, libc::TIOCSCTTY as _, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let hup = if ignore_hup {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            libc::signal(libc::SIGHUP, hup);
            // a test run in the background of a script inherits these ignored,
            // and hdir and its shell keep what they inherit
            for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP] {
                libc::signal(sig, libc::SIG_DFL);
            }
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
    // the rest of the arrow, then quit once the cursor is seen on the file:
    // on a machine that stands still for a moment both would be read together,
    // and a `q` that comes with other keys is refused as pasted
    p.seen.clear();
    p.send(b"B");
    p.wait_text(DRAWN);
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
    std::str::from_utf8(&s).unwrap().trim().parse().unwrap()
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
    p.ended_cleanly(&home);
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

/// hdir reads the terminal on stdin or does not start: crossterm would else
/// open the terminal on a descriptor of its own, which the guard cannot swap.
#[test]
fn stdin_that_is_no_terminal_is_refused() {
    let home = Home::new();
    let (reader, _writer) = std::io::pipe().unwrap();
    let null = File::open("/dev/null").unwrap();
    for (what, fd) in [
        ("/dev/null", null.as_raw_fd()),
        ("a pipe", reader.as_raw_fd()),
    ] {
        let mut cmd = home.hdir("cwd");
        // SAFETY: dup2 is async-signal-safe; both live until after spawn
        unsafe {
            cmd.pre_exec(move || {
                libc::dup2(fd, 0);
                Ok(())
            });
        }
        // it still has the pty as its controlling terminal
        let mut p = spawn(cmd, true);
        let st = p.exit();
        assert_eq!(st.code(), Some(2), "{what}: {st:?}");
        p.wait_text("must be run in a terminal");
    }
}

/// `hdir </dev/tty` passes the check. macOS cannot watch `/dev/tty`, so it
/// ends at start there; elsewhere it runs, and the closed terminal ends it.
#[test]
fn stdin_from_dev_tty_does_not_outlive_the_terminal() {
    let home = Home::new();
    let mut cmd = home.hdir("cwd");
    // SAFETY: only async-signal-safe calls, on a literal path
    unsafe {
        cmd.pre_exec(|| {
            // runs before the terminal is made the controlling one: do
            // that here first, as `/dev/tty` needs it
            libc::setsid();
            libc::ioctl(1, libc::TIOCSCTTY as _, 0);
            let tty = libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR);
            if tty < 0 || libc::dup2(tty, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut p = spawn(cmd, true);
    p.wait_for("first frame or an end", |p| {
        let seen = String::from_utf8_lossy(&p.seen);
        seen.contains(DRAWN) || seen.contains("input reader")
    });
    p.drain(Duration::from_millis(300));
    p.close();
    let st = p.exit();
    let expected = if cfg!(target_os = "macos") { 1 } else { 0 };
    assert_eq!(st.code(), Some(expected), "{st:?}");
}

/// The session leader of the job control tests: not a test when run by hand.
/// It keeps the terminal's job control: `hdir` in a group of its own, started
/// by a `middle` process when it is to be orphaned, and moved between the
/// foreground and the background when the test asks by making a file.
#[test]
fn job_leader_mode() {
    let Some(home) = std::env::var_os("HDIR_TEST_JOBS") else {
        return;
    };
    let home = PathBuf::from(home);
    // hdir inherits this, so that in the background it is not stopped but goes
    // on looking at its terminal, which is what the tests are about
    // SAFETY: needed to move the foreground group from the background
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
    }
    let original = settings(0);
    put_file(&home, "original", &flags(&original));
    let mut middle = Command::new(std::env::current_exe().unwrap());
    middle
        .args(["--exact", "job_middle_mode", "--nocapture"])
        .env("HDIR_TEST_MIDDLE", &home)
        .env_remove("HDIR_TEST_JOBS");
    let mut middle = middle.spawn().unwrap();
    let hdir: libc::pid_t = wait_file(&home, "pid").parse().unwrap();
    // SAFETY: the group hdir leads, in this session
    let foreground = |pgrp: libc::pid_t| unsafe {
        assert_eq!(libc::tcsetpgrp(0, pgrp), 0);
    };
    foreground(hdir);
    // SAFETY: asks for this process's group
    let own = unsafe { libc::getpgrp() };
    wait_file(&home, "take");
    foreground(own);
    put_file(&home, "taken", "");
    if wait_either(&home, "orphan", "give") == "orphan" {
        // whoever has the terminal now has settings of its own
        if home.join("other-in-front").exists() {
            // another program of the shell's, in a group of its own
            // not waited for: the test kills it
            let other = std::mem::ManuallyDrop::new(
                Command::new("sleep")
                    .arg("120")
                    .process_group(0)
                    .spawn()
                    .unwrap(),
            );
            put_file(&home, "other", &other.id().to_string());
            foreground(other.id() as libc::pid_t);
            other_programs_settings(0);
        } else {
            // the shell is back at its prompt
            let mut t = original;
            if home.join("tostop").exists() {
                t.c_lflag |= libc::TOSTOP;
            }
            apply(0, &t);
        }
        put_file(&home, "leave", "");
        middle.wait().unwrap();
        put_file(&home, "orphaned", "");
        wait_file(&home, "give");
    }
    foreground(hdir);
    put_file(&home, "given", "");
    // without an orphaning it leaves when the test is done with it
    middle.wait().unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

/// Starts hdir in a group of its own and stays until told to leave.
#[test]
fn job_middle_mode() {
    let Some(home) = std::env::var_os("HDIR_TEST_MIDDLE") else {
        return;
    };
    let home = PathBuf::from(home);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hdir"));
    cmd.arg("--cwd-file")
        .arg(home.join("cwd"))
        .arg(home.join("work"))
        .env_remove("HDIR_TEST_MIDDLE")
        .env("TERM", "xterm-kitty")
        .process_group(0);
    // in front before it reads: a read from the background would stop it
    let default_ttou = home.join("default-ttou").exists();
    // SAFETY: only async-signal-safe calls; SIGTTOU is ignored (inherited)
    unsafe {
        cmd.pre_exec(move || {
            if libc::tcsetpgrp(0, libc::getpgrp()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // as under a real shell
            if default_ttou {
                libc::signal(libc::SIGTTOU, libc::SIG_DFL);
            }
            Ok(())
        });
    }
    // not waited for: this process leaves it behind
    let child = std::mem::ManuallyDrop::new(cmd.spawn().unwrap());
    put_file(&home, "pid", &child.id().to_string());
    wait_file(&home, "leave");
    std::process::exit(0);
}

fn put_file(home: &Path, name: &str, text: &str) {
    let part = home.join(format!("{name}.part"));
    std::fs::write(&part, text).unwrap();
    std::fs::rename(part, home.join(name)).unwrap();
}

/// For the helper processes: they give up by themselves.
fn wait_file(home: &Path, name: &str) -> String {
    let end = Instant::now() + LONG + LONG;
    loop {
        if let Ok(s) = std::fs::read_to_string(home.join(name)) {
            return s;
        }
        assert!(Instant::now() < end, "no {name}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_either(home: &Path, a: &'static str, b: &'static str) -> &'static str {
    let end = Instant::now() + LONG + LONG;
    loop {
        for name in [a, b] {
            if home.join(name).exists() {
                return name;
            }
        }
        assert!(Instant::now() < end, "no {a} or {b}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn settings(fd: libc::c_int) -> libc::termios {
    // SAFETY: an out parameter of the right type
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: only reads the settings
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
    t
}

fn apply(fd: libc::c_int, t: &libc::termios) {
    // SAFETY: settings read before
    assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, t) }, 0);
}

fn flags(t: &libc::termios) -> String {
    // `tostop` is the leader's to set; macOS adds `PENDIN` by itself
    format!(
        "{:x} {:x} {:x}",
        t.c_iflag,
        t.c_oflag,
        t.c_lflag & !(libc::TOSTOP | libc::PENDIN)
    )
}

/// Neither what hdir set (no echo) nor what it found (lines): echo, key by
/// key.
fn other_programs_settings(fd: libc::c_int) {
    let mut t = settings(fd);
    t.c_lflag |= libc::ECHO;
    t.c_lflag &= !libc::ICANON;
    apply(fd, &t);
}

/// hdir under a leader that does job control, drawn and in the foreground.
fn start_job(home: &Home) -> (Pty, Stray) {
    let mut leader = std::env::current_exe().unwrap();
    if home.path("as-login").exists() {
        // the same program under the name of `login`; copied by `cp`, so that
        // no descriptor of this process is writing to what it starts
        let login = home.path("login");
        let copied = Command::new("cp")
            .arg(&leader)
            .arg(&login)
            .status()
            .unwrap();
        assert!(copied.success());
        leader = login;
    }
    let mut cmd = Command::new(leader);
    home.env(&mut cmd);
    cmd.args(["--exact", "job_leader_mode", "--nocapture"])
        .env("HDIR_TEST_JOBS", home.0.path());
    let mut p = spawn(cmd, true);
    let pid = home.path("pid");
    p.wait_for("pid of hdir", |_| pid.exists());
    let hdir = Stray(read_pid(&pid));
    (p.drawn(), hdir)
}

/// Ask the leader for a step and wait until it is made.
fn ask(p: &mut Pty, home: &Home, step: &str, done: &str) {
    put_file(home.0.path(), step, "");
    let done = home.path(done);
    p.wait_for(step, |_| done.exists());
}

fn signal_stray(hdir: &Stray, sig: libc::c_int) {
    // SAFETY: the hdir this test started, still running
    unsafe {
        libc::kill(hdir.0, sig);
    }
}

/// `(parent, is in the foreground group of its terminal)`, so that the job
/// control tests cannot pass with hdir still in front. `None` when it has
/// ended.
fn job_of(hdir: &Stray) -> Option<(libc::pid_t, bool)> {
    let out = Command::new("ps")
        .args(["-o", "ppid=,pgid=,tpgid=", "-p", &hdir.0.to_string()])
        .output()
        .unwrap();
    let n: Vec<libc::pid_t> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    match n[..] {
        [parent, group, front] => Some((parent, group == front)),
        _ => None,
    }
}

fn wait_gone(p: &mut Pty, hdir: &Stray) {
    let end = Instant::now() + LONG;
    while hdir.running() {
        assert!(Instant::now() < end, "hdir is still running");
        p.drain(Duration::from_millis(20));
    }
}

/// In the background, stopped there and continued: the terminal is alive.
#[test]
fn hdir_in_the_background_of_a_living_terminal_is_left_alone() {
    let home = Home::new();
    let (mut p, hdir) = start_job(&home);
    ask(&mut p, &home, "take", "taken");
    assert!(!job_of(&hdir).unwrap().1, "still in the foreground");
    p.drain(Duration::from_secs(4));
    assert!(hdir.running(), "ended in the background");
    signal_stray(&hdir, libc::SIGSTOP);
    p.drain(Duration::from_millis(500));
    signal_stray(&hdir, libc::SIGCONT);
    p.drain(Duration::from_secs(4));
    assert!(hdir.running(), "ended after a stop in the background");
    ask(&mut p, &home, "give", "given");
    p.drain(Duration::from_millis(300));
    p.send(b"q");
    // the process that started hdir stayed until now; it leaves, so that the
    // ended hdir is reaped
    put_file(home.0.path(), "leave", "");
    wait_gone(&mut p, &hdir);
    assert!(home.path("cwd").exists(), "the end was cut short");
}

/// What a restore writes, in this order.
const RESTORE: [&str; 4] = [
    "\x1b[?1004l", // focus reports off
    "\x1b[<1u",    // the key flags popped
    "\x1b[?1049l", // the screen left
    "\x1b[?25h",   // the cursor shown
];

/// Orphan the hdir of [`start_job`] in the background (HDIR-270) and see that
/// it ends by itself. The terminal's settings are never its to change. The
/// screen it gives back only to a shell (the session leader) in front.
fn orphaned_hdir_ends(home: &Home, type_a_key: bool) {
    let other_in_front = home.path("other-in-front").exists();
    // under `login` a child of the leader is the shell itself
    let shell_in_front = !other_in_front || home.path("as-login").exists();
    let (mut p, hdir) = start_job(home);
    ask(&mut p, home, "take", "taken");
    let (parent, foreground) = job_of(&hdir).unwrap();
    assert!(!foreground, "still in the foreground");
    let master = p.master.as_ref().unwrap().as_raw_fd();
    p.drain(Duration::from_millis(50));
    let seen = p.seen.len();
    ask(&mut p, home, "orphan", "orphaned");
    let _other = other_in_front.then(|| Stray(read_pid(&home.path("other"))));
    // (it ends two seconds later: on a busy computer that can be before `ps`)
    if let Some((now, foreground)) = job_of(&hdir) {
        assert!(now != parent && !foreground, "not an orphan in the back");
    }
    if home.path("new-file").exists() {
        // the panel shows it at once
        put_file(&home.path("work"), "새 파일", "x");
    }
    if home.path("terminate").exists() && hdir.running() {
        signal_stray(&hdir, libc::SIGTERM);
    }
    let before = flags(&settings(master));
    if type_a_key {
        // crossterm spins on the EIO this gives
        p.send(b"x\r");
    }
    wait_gone(&mut p, &hdir);
    assert!(home.path("cwd").exists(), "the end was cut short");
    p.drain(Duration::from_millis(200));
    let original = std::fs::read_to_string(home.path("original")).unwrap();
    let after = flags(&settings(master));
    assert_eq!(after, before, "the terminal's settings were changed");
    assert_eq!(after == original, !other_in_front, "{after} / {original}");
    let written = String::from_utf8_lossy(&p.seen[seen..]);
    if !shell_in_front {
        for sequence in RESTORE {
            assert!(!written.contains(sequence), "{sequence:?} in {written:?}");
        }
        return;
    }
    let mut rest = &written[..];
    for sequence in RESTORE {
        assert_eq!(
            written.matches(sequence).count(),
            1,
            "{sequence:?}: {written:?}"
        );
        let at = rest
            .find(sequence)
            .unwrap_or_else(|| panic!("order: {written:?}"));
        rest = &rest[at + sequence.len()..];
    }
}

/// Its group orphaned (the process that started it is gone) and in the
/// background, where reads give EIO: there is no way back.
#[test]
fn an_orphaned_hdir_in_the_background_ends_when_a_key_is_typed() {
    orphaned_hdir_ends(&Home::new(), true);
}

#[test]
fn an_orphaned_hdir_in_the_background_ends_without_input() {
    orphaned_hdir_ends(&Home::new(), false);
}

/// With SIGTTOU as a shell leaves it.
#[test]
fn an_orphaned_hdir_from_a_shell_ends() {
    let home = Home::new();
    put_file(home.0.path(), "default-ttou", "");
    orphaned_hdir_ends(&home, true);
}

/// `stty tostop`: a write from the background is refused unless asked for.
#[test]
fn an_orphaned_hdir_gives_the_screen_back_under_tostop() {
    let home = Home::new();
    put_file(home.0.path(), "default-ttou", "");
    put_file(home.0.path(), "tostop", "");
    orphaned_hdir_ends(&home, true);
}

/// And one with something to draw meanwhile: the frame is refused, which is
/// no reason to end before the screen is given back (HDIR-530).
#[test]
fn an_orphaned_hdir_that_draws_under_tostop_gives_the_screen_back() {
    let home = Home::new();
    put_file(home.0.path(), "default-ttou", "");
    put_file(home.0.path(), "tostop", "");
    put_file(home.0.path(), "new-file", "");
    orphaned_hdir_ends(&home, false);
}

/// And one that is told to end before it knows that it was left behind: what
/// it undoes in the ordinary way is refused too.
#[test]
fn an_orphaned_hdir_ended_by_a_signal_under_tostop_gives_the_screen_back() {
    let home = Home::new();
    put_file(home.0.path(), "default-ttou", "");
    put_file(home.0.path(), "tostop", "");
    put_file(home.0.path(), "terminate", "");
    orphaned_hdir_ends(&home, false);
}

/// iTerm and Terminal.app: `login` leads the session, and the shell that gets
/// the terminal back is its child, in a group of its own.
#[test]
fn an_orphaned_hdir_gives_the_screen_back_to_a_shell_under_login() {
    let home = Home::new();
    put_file(home.0.path(), "as-login", "");
    put_file(home.0.path(), "other-in-front", "");
    orphaned_hdir_ends(&home, true);
}

#[test]
fn an_orphaned_hdir_writes_nothing_over_another_program() {
    let home = Home::new();
    put_file(home.0.path(), "other-in-front", "");
    orphaned_hdir_ends(&home, true);
}

/// The editor of the next test: not a test when run by hand. It takes the
/// terminal for a group of its own, as a shell or a job control editor does.
#[test]
fn foreground_editor_mode() {
    let Some(home) = std::env::var_os("HDIR_TEST_FG_EDITOR") else {
        return;
    };
    let home = PathBuf::from(home);
    // SAFETY: job control calls on this process and its own terminal
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        let before = libc::tcgetpgrp(0);
        assert_eq!(libc::setpgid(0, 0), 0);
        assert_eq!(libc::tcsetpgrp(0, libc::getpgrp()), 0);
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(libc::tcsetpgrp(0, before), 0);
    }
    put_file(&home, "edited", "");
}

/// `ssh -t host 'cd x; hdir'`: hdir's group is orphaned from the start, and
/// in the background while what it started has the terminal.
#[test]
fn an_orphaned_group_whose_program_has_the_terminal_is_left_alone() {
    let home = Home::new();
    let editor = home.script(
        "editor.sh",
        &format!(
            "exec '{}' --exact foreground_editor_mode --nocapture",
            std::env::current_exe().unwrap().display()
        ),
    );
    let mut cmd = Command::new("/bin/sh");
    home.env(&mut cmd);
    cmd.env("EDITOR", editor)
        .env("HDIR_TEST_FG_EDITOR", home.0.path())
        // two commands, so that the shell stays in the group; the inner one
        // says its pid and becomes hdir
        .args([
            "-c",
            "/bin/sh -c 'echo $$ > \"$3.part\"; mv \"$3.part\" \"$3\"; \
             exec \"$0\" --cwd-file \"$1\" \"$2\"' \"$0\" \"$1\" \"$2\" \"$3\"; exit $?",
        ])
        .arg(env!("CARGO_BIN_EXE_hdir"))
        .arg(home.path("cwd"))
        .arg(home.path("work"))
        .arg(home.path("pid"));
    let mut p = spawn(cmd, false);
    let pid = home.path("pid");
    p.wait_for("pid of hdir", |_| pid.exists());
    let _hdir = Stray(read_pid(&pid));
    let mut p = p.drawn();
    // as the pty was before hdir set it up
    let original = {
        let fresh = spawn(Command::new("true"), false);
        flags(&settings(fresh.master.as_ref().unwrap().as_raw_fd()))
    };
    p.send(b"\x1b[B");
    p.drain(Duration::from_millis(600));
    p.send(b"\x1bOS");
    p.wait_for("end of the editor", |_| home.path("edited").exists());
    p.drain(Duration::from_secs(1));
    assert!(
        p.running(),
        "ended while or after its editor had the terminal"
    );
    let master = p.master.as_ref().unwrap().as_raw_fd();
    p.send(b"q");
    p.ended_cleanly(&home);
    assert_eq!(flags(&settings(master)), original);
}

// ---- HDIR-289: signals while hdir ends ----

/// hdir has given the screen back: from here on it waits for what is not
/// done yet.
const SCREEN_LEFT: &str = "\x1b[?1049l";

/// The folder history never answers from now on: a pipe with no writer is in
/// the place of its file, so the save at the end hangs and is given up on
/// after its limit (2 s). Before hdir starts: a folder counts as visited after
/// 3 s, and on a slow machine that save was done before the pipe was there.
fn stuck_history(home: &Home) {
    let file = home.path(".config/hdir/visits.toml");
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success(), "mkfifo: {made:?}");
}

/// Ended through the normal end after really waiting for the stuck save, and
/// far below the two minutes an upload may take.
fn ended_after_the_wait(p: &mut Pty, home: &Home, began: Instant) {
    p.ended_cleanly(home);
    let took = began.elapsed();
    assert!(took >= Duration::from_secs(1), "nothing was waited for");
    assert!(took < LONG, "{took:?}");
}

#[test]
fn more_hangups_do_not_cut_the_end_short() {
    for sig in [libc::SIGHUP, libc::SIGTERM] {
        let home = Home::new();
        stuck_history(&home);
        let mut p = start(&home, false);
        let began = Instant::now();
        p.signal(sig);
        p.wait_text(SCREEN_LEFT);
        for _ in 0..5 {
            p.drain(Duration::from_millis(100));
            p.signal(sig);
        }
        ended_after_the_wait(&mut p, &home, began);
    }
}

#[test]
fn a_terminal_closed_while_a_quit_waits_does_not_cut_it_short() {
    let home = Home::new();
    stuck_history(&home);
    let mut p = start(&home, false);
    let began = Instant::now();
    p.send(b"q");
    p.wait_text(SCREEN_LEFT);
    p.drain(Duration::from_millis(200));
    p.close();
    ended_after_the_wait(&mut p, &home, began);
}

/// The way back from a program fails on a terminal that is gone: that is an
/// end like any other.
#[test]
fn hangups_after_a_terminal_closed_under_a_command_do_not_cut_the_end_short() {
    let home = Home::new();
    stuck_history(&home);
    let mut p = start(&home, false);
    // the folder counts as visited after 3 s: its save hangs from then on
    // (after a command the panel is being read, and the end would add none)
    p.drain(Duration::from_secs(5));
    shell_command(&mut p, "echo in''side; cat");
    p.wait_text("inside");
    let began = Instant::now();
    p.close();
    // the cwd file comes after the save that hangs; once all is done hdir
    // lets go of the signals, and a last one could then be what ends it
    while p.running() && !home.path("cwd").exists() && began.elapsed() < LONG {
        p.signal(libc::SIGHUP);
        std::thread::sleep(Duration::from_millis(20));
    }
    ended_after_the_wait(&mut p, &home, began);
}

#[test]
fn ctrl_c_still_cuts_the_wait_of_a_quit_short() {
    use std::os::unix::process::ExitStatusExt;
    let home = Home::new();
    stuck_history(&home);
    let mut p = start(&home, false);
    p.send(b"q");
    p.wait_text(SCREEN_LEFT);
    // more than once: hdir lets go of the signal just after that text, and
    // on a busy machine a later single one could come after the wait
    // (read on: macOS keeps a process whose output nobody takes from ending)
    let began = Instant::now();
    while p.running() && began.elapsed() < LONG {
        p.signal(libc::SIGINT);
        p.drain(Duration::from_millis(10));
    }
    let st = p.exit();
    assert_eq!(st.signal(), Some(libc::SIGINT), "{st:?}");
}

/// hdir's own temporary files in `dir`.
fn temp_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".hdir-"))
        .collect()
}

/// hdir in the middle of a copy: a source of 4 GB (sparse) takes seconds. The
/// copy is written in full as far as it gets. Had it been done by the time of
/// the signal, it would be in `to` under its own name.
fn copying(home: &Home) -> Pty {
    std::fs::create_dir(home.path("work/to")).unwrap();
    let big = File::create(home.path("work/zz-big")).unwrap();
    big.set_len(4 << 30).unwrap();
    let mut p = start(home, false);
    // the other panel into `to`, back, the cursor on the last entry
    // (`End` stops at the first file first when folders and files are both shown)
    for keys in [
        &b"\t"[..],
        b"\x1b[H",
        b"\x1b[B",
        b"\r",
        b"\t",
        b"\x1b[F",
        b"\x1b[F",
        b"\x1b[15~",
    ] {
        p.send(keys);
        p.drain(Duration::from_millis(600));
    }
    p.send(b"\r");
    p.wait_for("temporary file of the copy", |_| {
        !temp_files(&home.path("work/to")).is_empty()
    });
    p
}

#[test]
fn a_copy_cut_by_hangups_leaves_no_temporary_file() {
    let home = Home::new();
    let mut p = copying(&home);
    p.signal(libc::SIGHUP);
    for _ in 0..20 {
        p.signal(libc::SIGHUP);
        p.drain(Duration::from_millis(5));
    }
    p.exit();
    let left: Vec<_> = std::fs::read_dir(home.path("work/to")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    assert!(home.path("cwd").exists(), "the end was cut short");
}

#[test]
fn a_copy_cut_by_a_closed_terminal_leaves_no_temporary_file() {
    let home = Home::new();
    let mut p = copying(&home);
    p.close();
    p.exit();
    let left: Vec<_> = std::fs::read_dir(home.path("work/to")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    assert!(home.path("cwd").exists(), "the end was cut short");
}

/// An `ssh` and an `scp` that take this computer for the server. The upload
/// (a copy to the server) says when it starts and takes 4 s.
fn fake_ssh(home: &Home) {
    std::fs::create_dir_all(home.path("bin")).unwrap();
    std::fs::create_dir_all(home.path(".ssh")).unwrap();
    std::fs::write(home.path(".ssh/config"), "Host fakebox\n").unwrap();
    // the options up to `--`, the host, then the command
    home.script(
        "bin/ssh",
        r#"while [ $# -gt 0 ] && [ "$1" != -- ]; do shift; done
shift 2 || exit 0
[ $# -gt 0 ] || exit 0
exec /bin/sh -c "$*""#,
    );
    let started = home.path("uploading");
    home.script(
        "bin/scp",
        &format!(
            r#"while [ "$1" != -- ]; do shift; done
from=${{2#fakebox:}} to=${{3#fakebox:}}
if [ "$to" != "$3" ]; then : > '{}'; sleep 4; fi
exec cp -p -- "$from" "$to""#,
            started.display()
        ),
    );
}

/// An edited file of a server is saved there though the window is closed in
/// the middle of its upload.
#[test]
fn an_upload_survives_the_terminal() {
    let home = Home::new();
    fake_ssh(&home);
    let edited = home.path("work/zqmark");
    let editor = home.script("editor.sh", "printf editor-is-on; echo edited >> \"$1\"");
    let mut cmd = home.hdir("cwd");
    cmd.env("EDITOR", editor);
    let path = format!("{}:/usr/bin:/bin", home.path("bin").display());
    cmd.env("PATH", path);
    let mut p = spawn(cmd, false).drawn();
    p.send(b"\x1b[1;3P");
    p.wait_text("fakebox");
    p.drain(Duration::from_millis(600));
    // below `Local`
    // the one server is the last row: the drives of this machine are above it
    p.send(b"\x1b[F");
    p.drain(Duration::from_millis(600));
    p.send(b"\r");
    // "fakebox connected" (drawn over "Connecting…", so in pieces); the path
    // in the title may be cut on the left
    p.wait_text("connect");
    p.drain(Duration::from_secs(1));
    // down from `..` to the file, F4
    p.send(b"\x1b[B");
    p.drain(Duration::from_millis(600));
    p.send(b"\x1bOS");
    p.wait_text("editor-is-on");
    p.wait_for("upload", |_| home.path("uploading").exists());
    assert_eq!(std::fs::read_to_string(&edited).unwrap(), "x");
    // as from a shell whose window closes: to all of hdir's process group
    // SAFETY: the group this test's own child leads
    unsafe {
        libc::kill(-(p.child.id() as libc::pid_t), libc::SIGHUP);
    }
    p.close();
    p.ended_cleanly(&home);
    assert_eq!(std::fs::read_to_string(&edited).unwrap(), "xedited\n");
}

/// A config file that nobody ever writes to: opening it hangs, as on a drive
/// that does not answer. hdir starts all the same, and leaves the folder as
/// it is (HDIR-290).
#[test]
fn a_config_folder_that_does_not_answer_does_not_keep_hdir_from_starting() {
    let home = Home::new();
    let file = |n: &str| home.path(".config/hdir").join(n);
    std::fs::remove_file(file("config.toml")).unwrap();
    let made = Command::new("mkfifo").arg(file("config.toml")).status();
    assert!(made.unwrap().success());
    for name in ["favorites.toml", "aliases.toml", "last-place.toml"] {
        std::fs::write(file(name), "# mine\n").unwrap();
    }
    let mut p = start(&home, false);
    p.wait_text("does not answer");
    p.signal(libc::SIGTERM);
    p.ended_cleanly(&home);
    for name in ["favorites.toml", "aliases.toml", "last-place.toml"] {
        assert_eq!(std::fs::read_to_string(file(name)).unwrap(), "# mine\n");
    }
    let all = std::fs::read_dir(home.path(".config/hdir")).unwrap();
    assert_eq!(all.count(), 4, "nothing else was written");
}

// ---- HDIR-349: a shell that has the terminal for a while ----

/// `\ !` typed on hdir's screen.
fn open_the_shell(p: &mut Pty) {
    p.send(b"\\");
    p.wait_text("Shell here");
    p.send(b"!");
}

/// hdir with `shell` as the person's shell, the shell opened.
fn open_shell(home: &Home, shell: &Path, ignore_hup: bool) -> Pty {
    let mut cmd = home.hdir("cwd");
    cmd.env("SHELL", shell);
    let mut p = spawn(cmd, ignore_hup).drawn();
    open_the_shell(&mut p);
    p
}

/// A script that waits for the file `go` (a minute at most: nothing is left
/// behind by a test that fails).
fn until_go(home: &Home) -> String {
    format!(
        "n=0; while [ ! -e '{}' ] && [ $n -lt 1200 ]; do sleep 0.05; n=$((n+1)); done",
        home.path("go").display()
    )
}

fn create(home: &Home, name: &str) {
    std::fs::write(home.path(name), "").unwrap();
}

/// hdir's screen is drawn again after the shell's banner.
fn back(p: &mut Pty) {
    p.wait_for("hdir's screen again", |p| {
        let seen = String::from_utf8_lossy(&p.seen);
        seen.rsplit_once("comes back")
            .is_some_and(|(_, after)| after.contains(DRAWN))
    });
}

/// Back on hdir's screen, alive and answering: then quit.
fn quits_after_the_shell(p: &mut Pty, home: &Home) {
    back(p);
    assert!(p.running(), "ended with the shell");
    p.send(b"q");
    p.ended_cleanly(home);
}

#[test]
fn a_shell_gets_the_folder_and_its_mark_and_hdir_comes_back() {
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!(
            "printf '%s|%s' \"$HDIR_SUBSHELL\" \"$(pwd)\" > '{}'; exit 3",
            home.path("told").display()
        ),
    );
    let mut p = open_shell(&home, &shell, false);
    quits_after_the_shell(&mut p, &home);
    let told = std::fs::read_to_string(home.path("told")).unwrap();
    assert!(told.starts_with("1|"), "{told}");
    assert!(told.ends_with("/work"), "{told}");
}

/// An interactive shell makes itself the foreground group; one that is killed
/// leaves it so, and hdir must take the terminal back.
#[test]
fn a_shell_that_is_killed_leaves_the_terminal_to_hdir() {
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        "exec /bin/bash --norc --noprofile -i -c 'kill -9 $$'",
    );
    let mut p = open_shell(&home, &shell, false);
    quits_after_the_shell(&mut p, &home);
}

/// A real interactive bash at its prompt.
fn bash_prompt(home: &Home) -> Pty {
    for rc in [".bash_profile", ".bashrc"] {
        std::fs::write(home.path(rc), "PS1='sub$ '\n").unwrap();
    }
    let mut p = open_shell(home, Path::new("/bin/bash"), false);
    p.wait_text("sub$ ");
    p
}

#[test]
fn ctrl_c_and_ctrl_z_belong_to_the_shell() {
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let home = Home::new();
    let mut p = bash_prompt(&home);
    // each waits for output, which the echo of what was typed is not
    p.send(b"sh -c 'echo rea''dy1; exec sleep 100'\r");
    p.wait_text("ready1");
    p.send(b"\x03");
    p.send(b"echo do''ne1\r");
    p.wait_text("done1");
    p.send(
        b"sh -c 'trap \"echo co''nt; exit\" CONT; echo rea''dy2; while :; do sleep 0.1; done'\r",
    );
    p.wait_text("ready2");
    p.send(b"\x1a");
    p.wait_text("Stopped");
    assert!(p.running(), "hdir ended");
    // said once it has the terminal again
    p.send(b"fg\r");
    p.wait_text("cont\r");
    p.send(b"sh -c 'echo rea''dy3; exec sleep 100'\r");
    p.wait_text("ready3");
    p.send(b"\x1c");
    p.send(b"echo do''ne2\r");
    p.wait_text("done2");
    p.send(b"exit\r");
    quits_after_the_shell(&mut p, &home);
}

/// Nothing above hdir's shell could bring a stopped one back.
#[test]
fn a_shell_that_suspends_itself_goes_on() {
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let home = Home::new();
    let mut p = bash_prompt(&home);
    p.send(b"suspend -f\r");
    p.send(b"echo do''ne1\r");
    p.wait_text("done1");
    p.send(b"exit\r");
    quits_after_the_shell(&mut p, &home);
}

/// Stopped from elsewhere while one of its jobs has the terminal (an editor
/// in the shell), the shell is continued and the job keeps the keys.
#[test]
fn a_stopped_shell_does_not_take_the_terminal_from_its_job() {
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let home = Home::new();
    // the job stops its own shell and speaks once that one goes on
    let job = home.script(
        "job",
        "kill -STOP $PPID; \
         while ps -o state= -p $PPID | grep -q T; do sleep 0.05; done; \
         echo rea''dy; read line; echo got-$line",
    );
    let mut p = bash_prompt(&home);
    p.send(format!("{}\r", job.display()).as_bytes());
    p.wait_text("ready");
    p.send(b"ping\r");
    p.wait_text("got-ping");
    p.send(b"exit\r");
    quits_after_the_shell(&mut p, &home);
}

#[test]
fn a_shell_that_stops_itself_again_and_again_goes_on() {
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!(
            "kill -STOP $$; kill -STOP $$; kill -STOP $$; : > '{}'",
            home.path("done").display()
        ),
    );
    let mut p = open_shell(&home, &shell, false);
    quits_after_the_shell(&mut p, &home);
    assert!(home.path("done").exists());
}

/// A shell without job control shares hdir's group: a Ctrl+Z reaches both,
/// and hdir must not be stopped with it. hdir runs here as the job of a shell
/// (its group is not orphaned, where a stop would be dropped).
#[test]
fn ctrl_z_in_a_shell_without_job_control_stops_nothing_for_good() {
    if !Path::new("/bin/bash").exists() {
        return;
    }
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!(
            "trap ': > \"{}\"' CONT; printf shell-is-on; {}; : > '{}'",
            home.path("continued").display(),
            until_go(&home),
            home.path("done").display()
        ),
    );
    let mut cmd = Command::new("/bin/bash");
    home.env(&mut cmd);
    cmd.env("SHELL", shell)
        .args(["--norc", "--noprofile", "-c"])
        .args(["set -m; \"$@\"; echo wrapper-said-$?; exit 0", "wrapper"])
        .arg(env!("CARGO_BIN_EXE_hdir"))
        .arg("--cwd-file")
        .arg(home.path("cwd"))
        .arg(home.path("work"));
    let mut p = spawn(cmd, false).drawn();
    open_the_shell(&mut p);
    p.wait_text("shell-is-on");
    p.send(b"\x1a");
    p.wait_for("the shell continued", |_| home.path("continued").exists());
    create(&home, "go");
    back(&mut p);
    assert!(home.path("done").exists());
    p.send(b"q");
    // the first status the shell above hears of is that of the end
    p.wait_text("wrapper-said-0");
    assert!(!String::from_utf8_lossy(&p.seen).contains("wrapper-said-1"));
}

/// Ignored when hdir started, it stays ignored in the shell.
#[test]
fn an_ignored_sigquit_stays_ignored_in_the_shell() {
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!("kill -QUIT $$; : > '{}'", home.path("survived").display()),
    );
    let mut cmd = Command::new("/bin/sh");
    home.env(&mut cmd);
    cmd.env("SHELL", shell)
        .args(["-c", "trap '' QUIT; exec \"$@\"", "wrapper"])
        .arg(env!("CARGO_BIN_EXE_hdir"))
        .arg("--cwd-file")
        .arg(home.path("cwd"))
        .arg(home.path("work"));
    let mut p = spawn(cmd, false).drawn();
    open_the_shell(&mut p);
    quits_after_the_shell(&mut p, &home);
    assert!(home.path("survived").exists());
}

/// What is typed or pasted beyond `exit` is not hdir's to run.
#[test]
fn what_follows_exit_does_not_reach_hdir() {
    let home = Home::new();
    let shell = home.script("shell-here", "printf shell-is-on; read line");
    let mut p = open_shell(&home, &shell, false);
    p.wait_text("shell-is-on");
    // `q` would quit (no question is asked here)
    p.send(b"exit\rq");
    stays_after_the_shell(&mut p, &home);
}

/// Nor is what was typed before the shell was up, and never read.
#[test]
fn what_is_typed_ahead_of_the_shell_does_not_reach_hdir() {
    let home = Home::new();
    let shell = home.script("shell-here", &until_go(&home));
    let mut p = start_with(&home, &shell);
    open_the_shell(&mut p);
    // the last words of hdir's own
    p.wait_text("comes back");
    p.send(b"q");
    create(&home, "go");
    stays_after_the_shell(&mut p, &home);
}

/// The key of a shell that comes with others is a paste: the rest of it would
/// be typed into that shell (HDIR-484).
#[test]
fn a_shell_key_that_comes_with_other_keys_opens_none() {
    let home = Home::new();
    let shell = home.script("shell-here", ":");
    let mut p = start_with(&home, &shell);
    p.send(b"\\");
    p.wait_text("Shell here");
    p.send(b"!q");
    p.drain(Duration::from_secs(1));
    assert!(p.running(), "the `q` of a paste ended hdir");
    assert!(!String::from_utf8_lossy(&p.seen).contains("comes back"));
    p.send(b"q");
    p.ended_cleanly(&home);
}

fn start_with(home: &Home, shell: &Path) -> Pty {
    let mut cmd = home.hdir("cwd");
    cmd.env("SHELL", shell);
    spawn(cmd, false).drawn()
}

/// Back, and still there a while later: then quit.
fn stays_after_the_shell(p: &mut Pty, home: &Home) {
    back(p);
    // there is nothing to wait for: a key that got through would end it
    p.drain(Duration::from_secs(1));
    assert!(p.running(), "a key meant for the shell reached hdir");
    p.send(b"q");
    p.ended_cleanly(home);
}

#[test]
fn a_sigterm_during_a_shell_ends_hdir_after_it() {
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!(
            "printf shell-is-on; {}; : > '{}'",
            until_go(&home),
            home.path("shell-ended").display()
        ),
    );
    let mut p = open_shell(&home, &shell, false);
    p.wait_text("shell-is-on");
    p.signal(libc::SIGTERM);
    create(&home, "go");
    p.ended_cleanly(&home);
    assert!(home.path("shell-ended").exists(), "the shell was cut short");
}

#[test]
fn a_terminal_closed_under_a_shell_ends_hdir_after_it() {
    let home = Home::new();
    let shell = home.script(
        "shell-here",
        &format!("trap '' HUP; printf shell-is-on; {}", until_go(&home)),
    );
    let mut p = open_shell(&home, &shell, true);
    p.wait_text("shell-is-on");
    p.close();
    create(&home, "go");
    p.ended_cleanly(&home);
}

// ---- the mouse of the terminal (HDIR-503) ----

const MOUSE_ASK: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
const MOUSE_END: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";

/// What the terminal was last told of its mouse in `text`.
fn mouse_is_on(text: &str) -> bool {
    text.rfind(MOUSE_ASK) > text.rfind(MOUSE_END)
}

#[test]
fn an_editor_and_the_shell_after_hdir_have_the_mouse_to_themselves() {
    let home = Home::new();
    let editor = home.script(
        "editor.sh",
        &format!(
            "printf editor-is-on; until [ -e '{}' ]; do sleep 0.1; done; printf editor-is-off",
            home.path("go").display()
        ),
    );
    let mut cmd = home.hdir("cwd");
    cmd.env("EDITOR", editor);
    let mut p = spawn(cmd, false).drawn();
    assert!(mouse_is_on(&String::from_utf8_lossy(&p.seen)));
    // a press on the file, which is in the second row of the list: without
    // it the cursor is on `..`, which no editor opens
    p.send(b"\x1b[<0;5;5M\x1b[<0;5;5m");
    p.drain(Duration::from_millis(600));
    p.send(b"\x1bOS");
    p.wait_text("editor-is-on");
    let text = String::from_utf8_lossy(&p.seen).into_owned();
    let (before, _) = text.split_once("editor-is-on").unwrap();
    assert!(!mouse_is_on(before));
    create(&home, "go");
    // (a key that comes before the screen is drawn is taken for a paste, and
    // a paste does not quit)
    p.wait_for("mouse and screen after the editor", |p| {
        let text = String::from_utf8_lossy(&p.seen);
        let after = text.split_once("editor-is-off");
        after.is_some_and(|(_, after)| after.contains(MOUSE_ASK) && after.contains(DRAWN))
    });
    p.send(b"q");
    p.ended_cleanly(&home);
    p.drain(Duration::from_millis(100));
    let text = String::from_utf8_lossy(&p.seen);
    assert!(!mouse_is_on(&text));
    // and before the screen is left
    assert!(text.rfind(MOUSE_END) < text.rfind("\x1b[?1049l"));
}

#[test]
fn a_mouse_turned_off_in_the_settings_is_never_asked_for() {
    let home = Home::new();
    std::fs::write(
        home.path(".config/hdir/config.toml"),
        "splash = false\nconfirm_quit = false\nmouse = false\n",
    )
    .unwrap();
    let mut p = start(&home, false);
    p.send(b"q");
    p.ended_cleanly(&home);
    assert!(!String::from_utf8_lossy(&p.seen).contains("\x1b[?100"));
}
