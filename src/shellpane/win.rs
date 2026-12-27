//! What Windows tells of the shell. There is no process in front of a
//! terminal there: what runs is what the shell started, and the folder is
//! told by PowerShell's prompt (see [`crate::subshell::panel_argv`]) or, for
//! other shells, read from the process.

use std::path::PathBuf;

/// The folder in Windows' own report, `9;9;C:\work` with or without quotes.
/// Any program can send it: a path on another computer would make this one
/// log in there, so only a drive's is taken.
pub fn told_folder(path: &[u8]) -> Option<PathBuf> {
    let path = std::str::from_utf8(path).ok()?;
    let path = path
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path);
    let drive = matches!(path.as_bytes(), [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic());
    let odd = path
        .chars()
        .any(|c| c.is_control() || "\"<>|*?".contains(c));
    (drive && !odd).then(|| PathBuf::from(path))
}

/// Whether `exe` (the beginning of it) opens windows instead of using the
/// terminal: the shell does not wait for such a program. `None`: no program
/// that can be read.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn opens_windows(exe: &[u8]) -> Option<bool> {
    let at = |i: usize, n: usize| exe.get(i..i.checked_add(n)?);
    let start = u32::from_le_bytes(at(0x3c, 4)?.try_into().ok()?) as usize;
    if at(0, 2)? != b"MZ" || at(start, 4)? != b"PE\0\0" {
        return None;
    }
    // behind the signature and the file header, for 32 and 64 bits alike
    let subsystem = u16::from_le_bytes(at(start + 4 + 20 + 68, 2)?.try_into().ok()?);
    Some(subsystem == 2)
}

#[cfg(all(test, windows))]
pub(in crate::shellpane) use system::{Held, children, opens_windows as file_opens_windows};
#[cfg(windows)]
pub use system::{Newcomers, folder, let_ctrl_c_work, runs_program, with_trusted_libraries};

#[cfg(windows)]
mod system {
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant, SystemTime};

    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    };

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `open`. The terminal's code looks for a `conpty.dll` in the
    /// current folder too, which may hold anything: that folder is left out
    /// meanwhile. (Not for good: what hdir starts may inherit it, and the
    /// user's programs are to find what they find in any other terminal.)
    pub fn with_trusted_libraries<T>(open: impl FnOnce() -> T) -> T {
        static ONE: Mutex<()> = Mutex::new(());
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                // SAFETY: null stands for the usual order
                unsafe { SetDllDirectoryW(std::ptr::null()) };
            }
        }
        let _one = lock(&ONE);
        let _back = Back;
        // SAFETY: an empty string, ended by zero
        unsafe { SetDllDirectoryW([0u16].as_ptr()) };
        open()
    }

    /// A process can be told to ignore Ctrl+C, and what it starts inherits
    /// that: hdir started so (over ssh, by some launchers) would leave its
    /// shells without the key. From here on hdir does not ignore it either;
    /// in its screen the key comes as a key.
    pub fn let_ctrl_c_work() {
        // SAFETY: no handler is named: only the inherited mark is taken off
        unsafe { SetConsoleCtrlHandler(None, 0) };
    }

    /// Whether a program the process `shell` started still runs in its
    /// terminal.
    pub fn runs_program(shell: u32) -> bool {
        // (one that is gone meanwhile, or somebody else's: nothing to wait for)
        let mut programs = children(shell).into_iter().filter_map(open);
        programs.any(|child| !has_windows(&child))
    }

    /// How long ago a newcomer was started at most.
    const NEW: Duration = Duration::from_secs(3);

    /// Programs that a shell started just before its end. When a console
    /// closes, Windows ends the programs on it, but one that was just coming
    /// to it is missed at times: it would go on unseen, for ever if it does
    /// not end by itself.
    pub struct Newcomers {
        /// The shell's, as [`host`] tells it.
        console: usize,
        programs: Vec<OwnedHandle>,
    }

    impl Newcomers {
        /// Those of the process `shell`, which is gone itself. Not one that
        /// opens windows or has a console of its own: those stay.
        ///
        /// Somebody has to hold `shell` open, so that its number stays its
        /// own.
        pub fn of(shell: u32) -> Newcomers {
            let Some(console) = open(shell).and_then(|p| host(&p)) else {
                return Newcomers {
                    console: 0,
                    programs: Vec::new(),
                };
            };
            let access =
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
            let new = children(shell).into_iter().filter_map(|pid| {
                let child = open_for(access, pid)?;
                let new = age(&child)? < NEW;
                // (without the mark it has not come to any console yet: a few
                // ms after its start. One without a console has the mark)
                let here = may_be_on(&child, console);
                let in_it = image(&child).and_then(|file| read_kind(&file)) == Some(false);
                (new && here && in_it).then_some(child)
            });
            Newcomers {
                console,
                programs: new.collect(),
            }
        }

        pub fn is_empty(&self) -> bool {
            self.programs.is_empty()
        }

        /// Ends those that are still there after `grace`, but not one that
        /// has come to a console of its own meanwhile.
        pub fn end(&self, grace: Duration) {
            let until = Instant::now() + grace;
            for process in &self.programs {
                let left = until.saturating_duration_since(Instant::now());
                let left = u32::try_from(left.as_millis()).unwrap_or(0);
                // SAFETY: an open process, with the right to wait for it
                let ended =
                    unsafe { WaitForSingleObject(process.as_raw_handle(), left) } == WAIT_OBJECT_0;
                if !ended && may_be_on(process, self.console) {
                    // SAFETY: an open process, with the right to end it
                    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
                }
            }
        }
    }

    /// The process is on `console`, or on none yet.
    fn may_be_on(process: &OwnedHandle, console: usize) -> bool {
        host(process).is_some_and(|h| h & SETTLED == 0 || h == console)
    }

    /// How long ago the process was started. Unknown when the clock was set
    /// back since: it would look new.
    fn age(process: &OwnedHandle) -> Option<Duration> {
        /// From 1601, where Windows counts from, to 1970.
        const BEFORE: Duration = Duration::from_secs(11_644_473_600);
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let began = Duration::from_nanos(began(process)?.checked_mul(100)?);
        (now.ok()? + BEFORE).checked_sub(began)
    }

    /// In the answer of [`host`]: it is settled which console the process is
    /// on. (Seen on Windows 11, it is written nowhere.)
    const SETTLED: usize = 1;

    /// The number of the process that is the console of `process`, with
    /// [`SETTLED`]; before that, of who started it.
    fn host(process: &OwnedHandle) -> Option<usize> {
        /// `ProcessConsoleHostProcess`, which windows-sys does not name.
        const CONSOLE_HOST: i32 = 49;
        let mut host = 0usize;
        // SAFETY: an open process and room for the one number that is asked
        let status = unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                CONSOLE_HOST,
                (&raw mut host).cast(),
                size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        (status >= 0).then_some(host)
    }

    /// The folder the process itself is in.
    pub fn folder(pid: u32) -> Option<PathBuf> {
        let pid = Pid::from_u32(pid);
        let mut system = System::new().ok()?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            false,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );
        let folder = system.process(pid)?.cwd()?.to_path_buf();
        folder.is_absolute().then_some(folder)
    }

    /// A process that is watched: held open, its number stays its own.
    #[cfg(test)]
    pub(in crate::shellpane) struct Held(OwnedHandle);

    #[cfg(test)]
    impl Held {
        pub fn of(pid: u32) -> Option<Held> {
            open_for(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, pid).map(Held)
        }

        /// It is on its console, or never will be on one.
        pub fn is_settled(&self) -> bool {
            host(&self.0).is_some_and(|h| h & SETTLED != 0)
        }

        /// Its file, for a message.
        pub fn name(&self) -> Option<PathBuf> {
            image(&self.0)
        }

        pub fn is_there(&self) -> bool {
            // SAFETY: an open process, with the right to wait for it
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) != WAIT_OBJECT_0 }
        }
    }

    fn owned(handle: HANDLE) -> Option<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: a new handle from a call that succeeded, owned by nobody else
        Some(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn open(pid: u32) -> Option<OwnedHandle> {
        open_for(PROCESS_QUERY_LIMITED_INFORMATION, pid)
    }

    fn open_for(access: u32, pid: u32) -> Option<OwnedHandle> {
        // SAFETY: a plain call, the handle is checked
        owned(unsafe { OpenProcess(access, 0, pid) })
    }

    /// What the process `parent` started and is still there. Not one that is
    /// older: its own parent ended long ago, and `parent` has that number now.
    pub(in crate::shellpane) fn children(parent: u32) -> Vec<u32> {
        let Some(since) = open(parent).and_then(|p| began(&p)) else {
            return Vec::new();
        };
        // SAFETY: a snapshot of all processes; the number is not used
        let Some(all) = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = Vec::new();
        // SAFETY: an open snapshot and an entry with its size set
        let mut more = unsafe { Process32FirstW(all.as_raw_handle(), &mut entry) };
        while more != 0 {
            if entry.th32ParentProcessID == parent && entry.th32ProcessID != parent {
                found.push(entry.th32ProcessID);
            }
            // SAFETY: as for `Process32FirstW`
            more = unsafe { Process32NextW(all.as_raw_handle(), &mut entry) };
        }
        found.retain(|&pid| {
            open(pid).is_some_and(|child| began(&child).is_none_or(|at| at >= since))
        });
        found
    }

    fn began(process: &OwnedHandle) -> Option<u64> {
        let mut times = [FILETIME::default(); 4];
        let [start, end, kernel, user] = &mut times;
        // SAFETY: an open process and four places to write to
        let ok = unsafe { GetProcessTimes(process.as_raw_handle(), start, end, kernel, user) } != 0;
        let start = u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime);
        ok.then_some(start)
    }

    fn has_windows(process: &OwnedHandle) -> bool {
        image(process).is_some_and(|file| opens_windows(&file))
    }

    /// The file of the program.
    fn image(process: &OwnedHandle) -> Option<PathBuf> {
        let mut path = vec![0u16; 32 * 1024];
        let mut len = path.len() as u32;
        // SAFETY: an open process, and `len` says how much room there is
        let ok = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
        };
        let path = std::ffi::OsString::from_wide(&path[..(len as usize).min(path.len())]);
        (ok != 0).then(|| path.into())
    }

    /// [`super::opens_windows`] of the file, read here and now.
    fn read_kind(file: &Path) -> Option<bool> {
        let mut start = Vec::new();
        let opened = std::fs::File::open(file).ok()?;
        opened.take(4096).read_to_end(&mut start).ok()?;
        super::opens_windows(&start)
    }

    /// Whether the program in this file opens windows. The file is read on
    /// a worker, its drive may be slow: until then it counts as one of the
    /// terminal, for which hdir waits and asks.
    pub(in crate::shellpane) fn opens_windows(file: &Path) -> bool {
        static KNOWN: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);
        const MANY: usize = 500;
        let mut known = lock(&KNOWN);
        if let Some(answer) = known.get(file) {
            return *answer;
        }
        if known.len() >= MANY {
            known.clear();
        }
        let file = file.to_path_buf();
        known.insert(file.clone(), false);
        drop(known);
        let read = move || {
            if read_kind(&file) == Some(true) {
                lock(&KNOWN).insert(file, true);
            }
        };
        let _ = std::thread::Builder::new()
            .name("shell-program".into())
            .spawn(read);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_on_a_drive_is_believed_and_no_other() {
        let of = |s: &str| told_folder(s.as_bytes()).map(|p| p.to_string_lossy().into_owned());
        for path in [r"C:\", r"C:\작업 1;2\a'b", "d:/x"] {
            assert_eq!(of(path).as_deref(), Some(path));
            assert_eq!(of(&format!("\"{path}\"")).as_deref(), Some(path));
        }
        // another computer would be asked to log this user in
        for path in [
            r"\\server\share",
            r"\\?\C:\x",
            r"\\.\pipe\x",
            "//server/share",
            r"\x",
            "C:",
            "C:x",
            "HKLM:\\Software",
            "/tmp",
            "",
            "\"",
            "C:\\a\u{1b}b",
            "C:\\a\"b",
            "C:\\a|b",
        ] {
            assert_eq!(of(path), None, "{path:?}");
        }
        assert_eq!(told_folder(b"C:\\\xff"), None);
    }

    #[test]
    fn a_program_that_opens_windows_is_told_from_one_of_the_terminal() {
        let exe = |subsystem: u8| {
            let mut e = vec![0u8; 0x80 + 24 + 70];
            e[..2].copy_from_slice(b"MZ");
            e[0x3c] = 0x80;
            e[0x80..0x84].copy_from_slice(b"PE\0\0");
            e[0x80 + 24 + 68] = subsystem;
            e
        };
        assert_eq!(opens_windows(&exe(2)), Some(true));
        assert_eq!(opens_windows(&exe(3)), Some(false));
        let whole = exe(2);
        for n in 0..whole.len() {
            assert_eq!(opens_windows(&whole[..n]), None, "{n}");
        }
        let mut far = exe(2);
        far[0x3c..0x40].copy_from_slice(&[0xff; 4]);
        assert_eq!(opens_windows(&far), None);
        assert_eq!(opens_windows(b"#!/bin/sh\n"), None);
    }
}
