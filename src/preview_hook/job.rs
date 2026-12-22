//! A Windows Job Object around a hook command, so ending it ends what it
//! started too (unix: the process group).
//!
//! The program is started suspended, put into the job and then resumed: it
//! has run no code before it is in the job, so nothing it starts can be left
//! outside. std gives no handle of the first thread on stable, so the
//! process's threads are found in a system snapshot.
//!
//! When anything here fails the hook still runs, without a job.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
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
    CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

/// The jobs of the hooks running now, by the program's pid. Each handle is
/// used and closed only under the lock.
static JOBS: Mutex<Vec<(u32, OwnedHandle)>> = Mutex::new(Vec::new());

fn jobs() -> MutexGuard<'static, Vec<(u32, OwnedHandle)>> {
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

/// The job of one run, in [`JOBS`]. Dropped, it ends whatever is left in the
/// job; [`Contained::release`] leaves it running.
pub(super) struct Contained {
    pid: u32,
}

impl Contained {
    /// The command ended by itself: what it left running stays, as on unix.
    pub(super) fn release(self) {
        if let Some((_, job)) = jobs().iter().find(|(p, _)| *p == self.pid) {
            set_limits(job, 0);
        }
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        jobs().retain(|(p, _)| *p != self.pid);
    }
}

/// Ends everything in the job of `pid`, if it has one.
pub(super) fn terminate(pid: u32) {
    if let Some((_, job)) = jobs().iter().find(|(p, _)| *p == pid) {
        // SAFETY: the job is open while it is in the list and we hold it
        unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
    }
}

#[cfg(test)]
pub(super) fn holds(pid: u32) -> bool {
    jobs().iter().any(|(p, _)| *p == pid)
}

/// Starts `cmd` in a job of its own.
pub(super) fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Option<Contained>)> {
    spawn_with(cmd, contain, resume)
}

/// [`spawn`] with the two steps that can fail given by the caller.
pub(super) fn spawn_with(
    cmd: &mut Command,
    contain: impl FnOnce(&Child) -> Option<OwnedHandle>,
    resume: impl FnOnce(&Child) -> bool,
) -> std::io::Result<(Child, Option<Contained>)> {
    let mut child = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
    let job = contain(&child);
    if !resume(&child) {
        // it never ran: end it and start over the plain way
        drop(job);
        let _ = child.kill();
        let _ = child.wait();
        return Ok((cmd.creation_flags(0).spawn()?, None));
    }
    let contained = job.map(|job| {
        jobs().push((child.id(), job));
        Contained { pid: child.id() }
    });
    Ok((child, contained))
}
