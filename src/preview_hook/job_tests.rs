//! The job around a hook on Windows. The hook program and its grandchild are
//! this test binary itself, run as [`helper`].

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Console::GetConsoleWindow;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use super::job;
use super::{Caps, RunError, kill_live, kill_pids, run_argv, run_argv_with};

/// Waited for at most; reached only when something is wrong.
const PATIENCE: Duration = Duration::from_secs(60);
/// A helper that is left alone ends by itself after this long.
const HELPER_LIFE: Duration = Duration::from_secs(120);

/// Not a test: what the other tests start. Does nothing in a normal run.
#[test]
fn helper() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |key: &str| args.iter().find_map(|a| a.strip_prefix(key));
    let Some(mode) = arg("hdir-helper=") else {
        return;
    };
    match mode {
        "sleep" => std::thread::sleep(HELPER_LIFE),
        "print" => println!("hi"),
        // SAFETY: no argument
        "window" => match unsafe { GetConsoleWindow() }.is_null() {
            true => println!("window-none"),
            false => println!("window-some"),
        },
        "parent-waits" | "parent-exits" => {
            let pids = PathBuf::from(arg("hdir-pids=").unwrap());
            // inherits the output pipe
            // left behind on purpose: the tests look at who ends it
            #[allow(clippy::zombie_processes)]
            let grandchild = command(&helper_argv("sleep", None)).spawn().unwrap();
            let tmp = pids.with_extension("tmp");
            let text = format!("{} {}", std::process::id(), grandchild.id());
            std::fs::write(&tmp, text).unwrap();
            std::fs::rename(&tmp, &pids).unwrap();
            println!("hi");
            if mode == "parent-waits" {
                std::thread::sleep(HELPER_LIFE);
            }
        }
        // alone in its process, so the handle count is its own
        "leak" => {
            let once = || {
                let argv: Vec<_> = helper_argv("print", None);
                run_argv(&argv, PATIENCE, Caps::DEFAULT, &AtomicBool::new(false)).unwrap();
            };
            // far fewer than the runs: one handle left per run shows
            const SLACK: u32 = 5;
            (0..5).for_each(|_| once());
            let before = settled_handle_count();
            (0..30).for_each(|_| once());
            // the reader threads' handles go a moment after the run
            let what = format!("the handles to return to {before} (+{SLACK})");
            wait_until(&what, || handle_count() <= before + SLACK);
            println!("handles-ok");
        }
        // alone in its process: `kill_live` ends every hook there is
        "kill-live" => {
            let r = start_waiting_hook();
            kill_live();
            assert!(r.grandchild.ends_within(PATIENCE));
            assert_eq!(r.worker.join().unwrap(), Err(RunError::Exit(Some(1))));
            println!("kill-live-ok");
        }
        other => panic!("unknown mode {other}"),
    }
}

fn helper_argv(mode: &str, pids: Option<&Path>) -> Vec<std::ffi::OsString> {
    let name = concat!(module_path!(), "::helper");
    let name = name.split_once("::").unwrap().1;
    let mut argv = vec![std::env::current_exe().unwrap().into_os_string()];
    for a in [name, "--exact", "--nocapture", "--test-threads=1"] {
        argv.push(a.into());
    }
    // further filters to libtest, which match nothing
    argv.push(format!("hdir-helper={mode}").into());
    if let Some(p) = pids {
        let mut a = std::ffi::OsString::from("hdir-pids=");
        a.push(p);
        argv.push(a);
    }
    argv
}

fn command(argv: &[std::ffi::OsString]) -> Command {
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]).stdin(Stdio::null());
    c
}

fn handle_count() -> u32 {
    let mut n = 0;
    // SAFETY: the pseudo handle of this process and a valid out pointer
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    assert_ne!(ok, 0);
    n
}

/// The count once it has held still for a while.
fn settled_handle_count() -> u32 {
    let (mut last, mut same) = (handle_count(), 0);
    wait_until("the handle count to settle", || {
        std::thread::sleep(Duration::from_millis(50));
        let n = handle_count();
        same = if n == last { same + 1 } else { 0 };
        last = n;
        same >= 10
    });
    last
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < end, "gave up waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A process held open (so its pid stays its own); ended on drop.
struct Proc(OwnedHandle);

impl Proc {
    fn open(pid: u32) -> Proc {
        // SAFETY: plain call; the handle is checked and then owned
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        assert!(!h.is_null(), "process {pid} cannot be opened");
        // SAFETY: a new handle nobody else owns
        Proc(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    fn ends_within(&self, d: Duration) -> bool {
        // SAFETY: the handle is open
        unsafe {
            WaitForSingleObject(self.0.as_raw_handle(), d.as_millis() as u32) == WAIT_OBJECT_0
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // SAFETY: the handle is open; ending an ended process only fails
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        self.ends_within(PATIENCE);
    }
}

/// The pids `parent-*` wrote: the hook's program and its grandchild.
fn read_pids(file: &Path) -> Option<(u32, u32)> {
    let text = std::fs::read_to_string(file).ok()?;
    let (a, b) = text.trim().split_once(' ')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

fn pid_file(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("pids of '한글' hook")
}

/// A hook running on a worker, once its grandchild is there.
struct Running {
    worker: std::thread::JoinHandle<Result<super::Captured, RunError>>,
    cancel: Arc<AtomicBool>,
    /// Set: the hook's clock jumps past its timeout.
    expire: Arc<AtomicBool>,
    child_pid: u32,
    _child: Proc,
    grandchild: Proc,
    _dir: tempfile::TempDir,
}

fn start_waiting_hook() -> Running {
    // never reached by the program's start, however slow the machine
    const TIMEOUT: Duration = Duration::from_secs(3600);
    let dir = tempfile::tempdir().unwrap();
    let file = pid_file(&dir);
    let argv = helper_argv("parent-waits", Some(&file));
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = Arc::clone(&cancel);
    let expire = Arc::new(AtomicBool::new(false));
    let e2 = Arc::clone(&expire);
    let worker = std::thread::spawn(move || {
        let now = || {
            let late = e2.load(Ordering::SeqCst);
            Instant::now() + if late { TIMEOUT * 2 } else { Duration::ZERO }
        };
        let try_wait = std::process::Child::try_wait;
        run_argv_with(&argv, TIMEOUT, Caps::DEFAULT, &c2, try_wait, now)
    });
    let mut pids = None;
    wait_until("the grandchild", || {
        pids = read_pids(&file);
        assert!(
            pids.is_some() || !worker.is_finished(),
            "the hook ended before it started its child"
        );
        pids.is_some()
    });
    let (child_pid, grandchild_pid) = pids.unwrap();
    Running {
        worker,
        cancel,
        expire,
        child_pid,
        _child: Proc::open(child_pid),
        grandchild: Proc::open(grandchild_pid),
        _dir: dir,
    }
}

#[test]
fn a_timed_out_hook_takes_its_grandchild_with_it() {
    let r = start_waiting_hook();
    r.expire.store(true, Ordering::SeqCst);
    assert_eq!(r.worker.join().unwrap(), Err(RunError::Timeout));
    assert!(r.grandchild.ends_within(PATIENCE));
    assert!(!job::holds(r.child_pid), "the job is closed with the run");
}

#[test]
fn a_cancelled_hook_takes_its_grandchild_with_it() {
    let r = start_waiting_hook();
    r.cancel.store(true, Ordering::SeqCst);
    assert_eq!(r.worker.join().unwrap(), Err(RunError::Cancelled));
    assert!(r.grandchild.ends_within(PATIENCE));
}

#[test]
fn killing_a_live_hook_ends_its_grandchild() {
    let r = start_waiting_hook();
    // what `kill_live` does when hdir ends, for this hook only
    kill_pids(&[r.child_pid]);
    assert!(r.grandchild.ends_within(PATIENCE));
    assert_eq!(r.worker.join().unwrap(), Err(RunError::Exit(Some(1))));
}

#[test]
fn kill_live_ends_a_running_hook_and_its_grandchild() {
    helper_passes("kill-live", "kill-live-ok");
}

#[test]
fn a_hook_that_ends_by_itself_leaves_its_grandchild_as_on_unix() {
    let dir = tempfile::tempdir().unwrap();
    let file = pid_file(&dir);
    let argv = helper_argv("parent-exits", Some(&file));
    let c = run_argv(&argv, PATIENCE, Caps::DEFAULT, &AtomicBool::new(false)).unwrap();
    assert!(String::from_utf8_lossy(&c.bytes).contains("hi"));
    let (child_pid, grandchild_pid) = read_pids(&file).unwrap();
    let grandchild = Proc::open(grandchild_pid);
    assert!(!grandchild.ends_within(Duration::from_millis(500)));
    assert!(!job::holds(child_pid), "the job is closed with the run");
}

/// The hook as started by `job`, with its grandchild there.
fn spawned_waiting(
    spawn: impl FnOnce(&mut Command) -> (std::process::Child, Option<job::Contained>),
) -> (std::process::Child, Option<job::Contained>, Proc, Proc) {
    let dir = tempfile::tempdir().unwrap();
    let file = pid_file(&dir);
    let mut cmd = command(&helper_argv("parent-waits", Some(&file)));
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let (child, contained) = spawn(&mut cmd);
    let mut pids = None;
    wait_until("the grandchild", || {
        pids = read_pids(&file);
        pids.is_some()
    });
    let (child_pid, grandchild_pid) = pids.unwrap();
    assert_eq!(child_pid, child.id());
    (
        child,
        contained,
        Proc::open(child_pid),
        Proc::open(grandchild_pid),
    )
}

#[test]
fn closing_the_job_ends_the_whole_tree() {
    // what the system does with the handle when hdir is gone
    for spawn in [job::spawn, job::spawn_off_console] {
        let (mut child, contained, c, g) = spawned_waiting(|cmd| spawn(cmd).unwrap());
        assert!(contained.as_ref().unwrap().has_job(), "a job was made");
        drop(contained);
        assert!(c.ends_within(PATIENCE) && g.ends_within(PATIENCE));
        child.wait().unwrap();
    }
}

/// (Where the tests themselves have no console, this shows only that it runs.)
#[test]
fn a_program_off_the_console_has_no_window_however_it_was_started() {
    let ways: [fn(&std::process::Child) -> bool; 2] = [job::resume, |_| false];
    for resume in ways {
        let mut cmd = command(&helper_argv("window", None));
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let (child, contained) =
            job::spawn_with(&mut cmd, CREATE_NO_WINDOW, job::contain, resume).unwrap();
        let out = child.wait_with_output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.contains("window-none"), "{out}");
        drop(contained);
    }
}

#[test]
fn a_hook_still_runs_when_no_job_can_be_made() {
    let (mut child, contained, c, g) =
        spawned_waiting(|cmd| job::spawn_with(cmd, 0, |_| None, job::resume).unwrap());
    assert!(!contained.as_ref().unwrap().has_job());
    assert!(!c.ends_within(Duration::from_millis(100)), "it is running");
    // `kill_live` and the timeout path both come through here
    kill_pids(&[child.id()]);
    assert!(c.ends_within(PATIENCE), "the hook itself is ended");
    child.wait().unwrap();
    drop(contained);
    drop(g);
}

#[test]
fn a_hook_that_cannot_be_resumed_is_started_again_without_suspending() {
    let mut first = None;
    let (mut child, contained, c, g) = spawned_waiting(|cmd| {
        job::spawn_with(cmd, 0, job::contain, |child| {
            first = Some(Proc::open(child.id()));
            false
        })
        .unwrap()
    });
    assert!(!contained.as_ref().unwrap().has_job());
    let first = first.expect("resume was asked");
    assert!(first.ends_within(PATIENCE), "the suspended one is ended");
    assert!(!c.ends_within(Duration::from_millis(100)), "it is running");
    kill_pids(&[child.id()]);
    assert!(c.ends_within(PATIENCE), "the hook itself is ended");
    child.wait().unwrap();
    drop(contained);
    drop(g);
}

#[test]
fn releasing_a_job_that_keeps_its_limit_leaves_the_tree_running() {
    let (mut child, contained, c, g) = spawned_waiting(|cmd| job::spawn(cmd).unwrap());
    // the limit cannot be cleared: closing the handle would end everything
    contained.unwrap().release_with(|_| false);
    assert!(!job::holds(child.id()));
    assert!(!g.ends_within(Duration::from_millis(500)));
    assert!(!c.ends_within(Duration::ZERO));
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn repeated_hooks_leak_no_handles() {
    helper_passes("leak", "handles-ok");
}

/// Runs a [`helper`] that checks something in a process of its own.
fn helper_passes(mode: &str, ok: &str) {
    let out = command(&helper_argv(mode, None)).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains(ok), "{out:?}");
}
