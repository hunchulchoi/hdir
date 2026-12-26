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
pub(in crate::shellpane) use system::{children, is_there, opens_windows as file_opens_windows};
#[cfg(windows)]
pub use system::{folder, let_ctrl_c_work, runs_program, with_trusted_libraries};

#[cfg(windows)]
mod system {
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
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
        let Some(began) = open(shell).and_then(|p| began(&p)) else {
            return false;
        };
        children(shell).into_iter().any(|pid| {
            // gone meanwhile, or somebody else's: nothing to wait for
            let Some(child) = open(pid) else {
                return false;
            };
            // (the number of a parent that ended long ago may be the shell's)
            self::began(&child).is_none_or(|at| at >= began) && !has_windows(&child)
        })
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

    #[cfg(test)]
    pub(in crate::shellpane) fn is_there(pid: u32) -> bool {
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;
        const STILL_ACTIVE: u32 = 259;
        let mut code = 0;
        let Some(process) = open(pid) else {
            return false;
        };
        // SAFETY: an open process and a place to write to
        let known = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } != 0;
        known && code == STILL_ACTIVE
    }

    fn owned(handle: HANDLE) -> Option<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: a new handle from a call that succeeded, owned by nobody else
        Some(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn open(pid: u32) -> Option<OwnedHandle> {
        // SAFETY: a plain call, the handle is checked
        owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })
    }

    pub(in crate::shellpane) fn children(parent: u32) -> Vec<u32> {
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
        let mut path = vec![0u16; 32 * 1024];
        let mut len = path.len() as u32;
        // SAFETY: an open process, and `len` says how much room there is
        let ok = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
        };
        if ok == 0 {
            return false;
        }
        let path = std::ffi::OsString::from_wide(&path[..(len as usize).min(path.len())]);
        opens_windows(Path::new(&path))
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
            let mut start = Vec::new();
            let opened = std::fs::File::open(&file);
            let read = opened.and_then(|f| f.take(4096).read_to_end(&mut start));
            if read.is_ok() && super::opens_windows(&start) == Some(true) {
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
