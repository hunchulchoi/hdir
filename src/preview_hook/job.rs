//! A Windows Job Object around a hook command, so ending it ends what it
//! started too (unix: the process group).
//!
//! The program is started suspended, put into the job and then resumed: it
//! has run no code before it is in the job, so nothing it starts can be left
//! outside. std gives no handle of the first thread on stable, so the
//! process's threads are found in a system snapshot.
//!
//! When anything here fails the hook still runs, without a job: then only the
//! program itself can be ended, not what it started.

use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    TerminateProcess,
};

/// What ending a hook goes through.
enum Held {
    /// The program and what it started.
    Job(OwnedHandle),
    /// No job could be had: the program alone.
    Process(OwnedHandle),
}

/// The hooks running now, by the program's pid. Each handle is used and
/// closed only under the lock.
static JOBS: Mutex<Vec<(u32, Held)>> = Mutex::new(Vec::new());

fn jobs() -> MutexGuard<'static, Vec<(u32, Held)>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes ownership of what a call returned, unless it failed.
fn owned(h: HANDLE) -> Option<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a new handle from a call that succeeded, owned by nobody else
    Some(unsafe { OwnedHandle::from_raw_handle(h) })
}

fn set_limits(job: &OwnedHandle, flags: u32) -> bool {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = flags;
    // SAFETY: an open job and a struct of the class and size passed
    unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) != 0
    }
}

/// A new job, not inheritable, that ends its processes when it is closed,
/// with `child` in it.
pub(super) fn contain(child: &Child) -> Option<OwnedHandle> {
    // SAFETY: no security attributes and no name
    let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
    if !set_limits(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) {
        return None;
    }
    // SAFETY: both handles are open
    let ok = unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
    (ok != 0).then_some(job)
}

/// Lets a child that was started suspended run. `false`: it is still
/// suspended.
pub(super) fn resume(child: &Child) -> bool {
    // SAFETY: a snapshot of all threads; the process id is not used
    let Some(snapshot) = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else {
        return false;
    };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: an open snapshot and an entry with its size set
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == child.id() {
            // SAFETY: plain call, the handle is checked
            let thread = owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) });
            if let Some(t) = thread {
                // SAFETY: an open thread. It returns the suspend count before
                // the call: a thread somebody else added is left as it was
                let before = unsafe { ResumeThread(t.as_raw_handle()) };
                resumed |= before != u32::MAX && before > 0;
            }
        }
        // SAFETY: as for `Thread32First`
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    resumed
}

/// The entry of one run in [`JOBS`]. Dropped, its handle is closed, which ends
/// whatever is left in a job; [`Contained::release`] leaves that running.
pub(crate) struct Contained {
    pid: u32,
}

impl Contained {
    /// Lists `child` with its job, or else with a handle to itself.
    fn list(child: &Child, job: Option<OwnedHandle>) -> Option<Contained> {
        let held = match job {
            Some(job) => Held::Job(job),
            None => Held::Process(child.as_handle().try_clone_to_owned().ok()?),
        };
        jobs().push((child.id(), held));
        Some(Contained { pid: child.id() })
    }

    /// The command ended by itself: what it left running stays, as on unix.
    pub(crate) fn release(self) {
        self.release_with(|job| set_limits(job, 0));
    }

    /// [`Contained::release`] with the step that can fail given by the caller.
    pub(super) fn release_with(self, clear: impl FnOnce(&OwnedHandle) -> bool) {
        let mut list = jobs();
        let Some(i) = list.iter().position(|(p, _)| *p == self.pid) else {
            return;
        };
        let (_, held) = list.remove(i);
        if let Held::Job(job) = held
            && !clear(&job)
        {
            // closing it would end what is to stay: it is left open, and
            // goes with hdir
            std::mem::forget(job);
        }
        // before `self` is dropped, which takes the lock again
        drop(list);
    }

    #[cfg(test)]
    pub(super) fn has_job(&self) -> bool {
        jobs()
            .iter()
            .any(|(p, h)| *p == self.pid && matches!(h, Held::Job(_)))
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        jobs().retain(|(p, _)| *p != self.pid);
    }
}

/// Ends the hook of `pid`, if it is listed: its whole job, or without one the
/// program.
pub(super) fn terminate(pid: u32) {
    if let Some((_, held)) = jobs().iter().find(|(p, _)| *p == pid) {
        // SAFETY: the handle is open while it is in the list and we hold it
        unsafe {
            match held {
                Held::Job(job) => TerminateJobObject(job.as_raw_handle(), 1),
                Held::Process(process) => TerminateProcess(process.as_raw_handle(), 1),
            };
        }
    }
}

#[cfg(test)]
pub(crate) fn holds(pid: u32) -> bool {
    jobs().iter().any(|(p, _)| *p == pid)
}

/// A job around a process that already runs, or else a handle to it.
pub(super) fn contain_running(child: &Child) -> Option<Contained> {
    Contained::list(child, contain(child))
}

/// Starts `cmd` in a job of its own.
pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Option<Contained>)> {
    spawn_with(cmd, 0, contain, resume)
}

/// [`spawn`] for a program that writes on a console: it gets one of its own
/// that is not shown.
pub(crate) fn spawn_off_console(cmd: &mut Command) -> std::io::Result<(Child, Option<Contained>)> {
    spawn_with(cmd, CREATE_NO_WINDOW, contain, resume)
}

/// [`spawn`] with more creation `flags`, and the two steps that can fail given
/// by the caller.
pub(super) fn spawn_with(
    cmd: &mut Command,
    flags: u32,
    contain: impl FnOnce(&Child) -> Option<OwnedHandle>,
    resume: impl FnOnce(&Child) -> bool,
) -> std::io::Result<(Child, Option<Contained>)> {
    let mut child = cmd.creation_flags(flags | CREATE_SUSPENDED).spawn()?;
    let job = contain(&child);
    if !resume(&child) {
        // it never ran: end it and start over the plain way
        drop(job);
        let _ = child.kill();
        let _ = child.wait();
        let child = cmd.creation_flags(flags).spawn()?;
        let contained = Contained::list(&child, None);
        return Ok((child, contained));
    }
    let contained = Contained::list(&child, job);
    Ok((child, contained))
}
