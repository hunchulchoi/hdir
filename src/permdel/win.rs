//! Empty and remove a folder on Windows through open handles, the way
//! `std::fs::remove_dir_all` does it
//! (`library/std/src/sys/fs/windows/remove_dir_all.rs`), with what that does
//! not give: several files at once on a network drive, a count, a cancel.
//!
//! The top folder is opened once, without following it, and must be the item
//! the user confirmed. Everything below is opened by its name relative to the
//! handle of the folder it is in, never following a reparse point.

use super::walk::{self, Watch};
use super::{FileId, RemoveAt, listing};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    ERROR_SHARING_VIOLATION, OBJ_DONT_REPARSE, RtlNtStatusToDosError, STATUS_DELETE_PENDING,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES,
    FileAttributeTagInfo, FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx,
    FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, FileStandardInfo,
    GetFileInformationByHandle, GetFileInformationByHandleEx, SYNCHRONIZE,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// How often a delete is tried again while something is about to let go.
const MAX_RETRIES: usize = 50;

/// The size of the listing buffer, in `u64`s for alignment.
const BUFFER: usize = 8192;

// the listing is read by these offsets
const _: () = {
    use std::mem::offset_of;
    type E = FILE_ID_BOTH_DIR_INFO;
    assert!(offset_of!(E, NextEntryOffset) == listing::NEXT_ENTRY_OFFSET);
    assert!(offset_of!(E, FileAttributes) == listing::FILE_ATTRIBUTES);
    assert!(offset_of!(E, FileNameLength) == listing::FILE_NAME_LENGTH);
    assert!(offset_of!(E, EaSize) == listing::EA_SIZE);
    assert!(offset_of!(E, FileName) == listing::FILE_NAME);
};

/// Remove the folder at `path` and all in it, if it is still `expect`.
pub(super) fn remove_folder(
    path: &Path,
    expect: FileId,
    watch: &mut Watch<'_>,
) -> Result<(), RemoveAt> {
    let top = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(RemoveAt::Unopened)?;
    let info = by_handle(&top).map_err(RemoveAt::Unopened)?;
    let id = id_in(&info);
    let tag = reparse_tag(&top, info.dwFileAttributes).map_err(RemoveAt::Unopened)?;
    if id != expect || !is_real_folder(info.dwFileAttributes, tag) {
        return Err(RemoveAt::Changed);
    }
    let threads = watch.threads.unwrap_or_else(|| {
        if crate::platform::on_another_computer(path) {
            walk::THREADS
        } else {
            1
        }
    });
    empty(top, threads, watch)
}

/// Remove the folder `hold` is open on and all in it, wherever it is by now:
/// what is at `path` is not asked. `hold` may keep it in its place (no
/// FILE_SHARE_DELETE; a file server finds what is in it by the path): it is
/// let go only when the folder is empty, and `let_go` is called then.
///
/// A handle that is of no use any longer (the connection to the server was
/// lost) leaves only the path: what is there goes if it still is `id`.
pub(super) fn remove_held(
    hold: File,
    path: &Path,
    id: Option<FileId>,
    let_go: &dyn Fn(),
) -> io::Result<()> {
    let (never, mut quiet) = (|| false, |_| {});
    let mut watch = Watch::new(&never, &mut quiet);
    let access = SYNCHRONIZE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    let top = match open_relative(&hold, &[], access, FILE_SYNCHRONOUS_IO_NONALERT) {
        Ok(Some(top)) => top,
        Ok(None) => return walk::folder_gone(state(&hold)),
        Err(e) => {
            drop(hold);
            return match id.map(|id| remove_folder(path, id, &mut watch)) {
                Some(Ok(())) => Ok(()),
                _ => Err(e),
            };
        }
    };
    let mut hold = Some(hold);
    let emptied = empty_then(top, 1, &mut watch, &mut || {
        hold = None;
        let_go();
    });
    match emptied {
        Ok(()) => Ok(()),
        Err(RemoveAt::Unopened(e) | RemoveAt::Io(e)) => Err(e),
        // (neither can be: nothing is compared, nobody cancels)
        Err(RemoveAt::Changed | RemoveAt::Cancelled) => Err(io::ErrorKind::Other.into()),
    }
}

/// What tells the folder `f` is open on from others; `None` where the file
/// system has nothing of the kind.
pub(super) fn id_of(f: &File) -> Option<FileId> {
    let id = id_in(&by_handle(f).ok()?);
    (id.1 != 0).then_some(id)
}

fn id_in(info: &BY_HANDLE_FILE_INFORMATION) -> FileId {
    FileId(
        u64::from(info.dwVolumeSerialNumber),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
    )
}

/// A folder of its own: not a link, junction or mount point. One with another
/// kind of reparse point (a cloud placeholder) is a folder like any other.
fn is_real_folder(attributes: u32, tag: u32) -> bool {
    attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !walk::is_link(attributes, tag)
}

/// The reparse tag of what `f` is open on; 0 when it has none (not asked
/// then: not every file system answers).
fn reparse_tag(f: &File, attributes: u32) -> io::Result<u32> {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(0);
    }
    tag_info(f).map(|info| info.ReparseTag)
}

/// The attributes and reparse tag of what `f` is open on, in one query where
/// the file system has it (see [`walk::attributes_and_tag`]).
fn attributes_and_tag(f: &File) -> io::Result<(u32, u32)> {
    static REFUSED: AtomicBool = AtomicBool::new(false);
    walk::attributes_and_tag(
        &REFUSED,
        &|| tag_info(f).map(|info| (info.FileAttributes, info.ReparseTag)),
        &|| Ok(by_handle(f)?.dwFileAttributes),
        &|e| {
            matches!(
                code(e),
                Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
            )
        },
    )
}

fn tag_info(f: &File) -> io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    // SAFETY: plain data, filled in by the call
    let mut info: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: a live handle, and the struct of this class with its size
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileAttributeTagInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(info)
    }
}

struct Frame {
    dir: File,
    /// Folders listed and not yet gone into.
    folders: Vec<Vec<u16>>,
    restart: bool,
}

impl Frame {
    fn new(dir: File) -> Self {
        Frame {
            dir,
            folders: Vec::new(),
            restart: true,
        }
    }
}

/// Empty the folder `top` and remove it. A stack of handles, not recursion.
fn empty(top: File, threads: usize, watch: &mut Watch<'_>) -> Result<(), RemoveAt> {
    empty_then(top, threads, watch, &mut || {})
}

/// The same; `emptied` is called when there is only `top` itself left to go.
fn empty_then(
    top: File,
    threads: usize,
    watch: &mut Watch<'_>,
    emptied: &mut dyn FnMut(),
) -> Result<(), RemoveAt> {
    let old = watch.old_disposition;
    let mut buffer = vec![0u64; BUFFER];
    let mut stack = vec![Frame::new(top)];
    while let Some(frame) = stack.last_mut() {
        if let Some(name) = frame.folders.pop() {
            if watch.cancelled() {
                return Err(RemoveAt::Cancelled);
            }
            let access = SYNCHRONIZE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
            let Some(sub) = open_relative(&frame.dir, &name, access, FILE_SYNCHRONOUS_IO_NONALERT)
                .map_err(RemoveAt::Io)?
            else {
                continue;
            };
            let (attributes, tag) = attributes_and_tag(&sub).map_err(RemoveAt::Io)?;
            if is_real_folder(attributes, tag) {
                stack.push(Frame::new(sub));
            } else {
                // a link or a file in its place since the listing
                drop(sub);
                if remove_retrying(&frame.dir, &name, ERROR_SHARING_VIOLATION, old)
                    .map_err(RemoveAt::Io)?
                {
                    watch.one_gone();
                }
            }
            continue;
        }
        if let Some((files, folders)) =
            list(&frame.dir, &mut buffer, frame.restart).map_err(RemoveAt::Io)?
        {
            frame.restart = false;
            frame.folders = folders;
            let dir = &frame.dir;
            let cancelled = watch
                .batch(&files, threads, &|name, removed| {
                    if remove_retrying(dir, name, ERROR_SHARING_VIOLATION, old)? {
                        removed.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok::<(), io::Error>(())
                })
                .map_err(|(_, e)| RemoveAt::Io(e))?;
            if cancelled {
                return Err(RemoveAt::Cancelled);
            }
            continue;
        }
        if stack.len() == 1 {
            emptied();
        }
        let Some(frame) = stack.last_mut() else {
            break;
        };
        // all listed and gone: the folder itself, by the empty name. Files may
        // take a moment to leave it.
        let removed =
            remove_retrying(&frame.dir, &[], ERROR_DIR_NOT_EMPTY, old).map_err(RemoveAt::Io)?;
        if !removed && stack.len() == 1 {
            // nothing above it fails when it is there after all
            return walk::folder_gone(state(&stack[0].dir)).map_err(RemoveAt::Io);
        }
        stack.pop();
        if removed && !stack.is_empty() {
            watch.one_gone();
        }
    }
    Ok(())
}

/// Whether what `f` is open on is marked for deletion, and how many names it
/// has.
pub(super) fn state(f: &File) -> io::Result<(bool, u32)> {
    // SAFETY: plain data, filled in by the call
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: a live handle, and the struct of this class with its size
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileStandardInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok((info.DeletePending, info.NumberOfLinks))
    }
}

type Names = Vec<Vec<u16>>;

/// The next names of the folder `dir`, the files (with every link) apart from
/// the real folders. `None`: there are no more.
fn list(dir: &File, buffer: &mut [u64], restart: bool) -> io::Result<Option<(Names, Names)>> {
    let class = if restart {
        FileIdBothDirectoryRestartInfo
    } else {
        FileIdBothDirectoryInfo
    };
    // how much is filled in is not told: nothing of the call before stays
    buffer.fill(0);
    let bytes = size_of_val(buffer);
    let room = u32::try_from(bytes).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: a live handle, and `buffer` holds `room` bytes
    let ok = unsafe {
        GetFileInformationByHandleEx(dir.as_raw_handle(), class, buffer.as_mut_ptr().cast(), room)
    };
    if ok == 0 {
        let e = io::Error::last_os_error();
        return match code(&e) {
            Some(c) if listing::ended(c, restart) => Ok(None),
            _ => Err(e),
        };
    }
    // SAFETY: the same memory as bytes, all of it initialized
    let filled = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), bytes) };
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    let dot = u16::from(b'.');
    for entry in listing::parse(filled)? {
        if entry.name == [dot] || entry.name == [dot, dot] {
            continue;
        }
        if is_real_folder(entry.attributes, entry.tag) {
            folders.push(entry.name);
        } else {
            files.push(entry.name);
        }
    }
    Ok(Some((files, folders)))
}

/// `name` in the folder `parent`, never followed if it is a reparse point
/// (the empty name: `parent` itself once more). `None`: it is gone, or about
/// to be.
fn open_relative(
    parent: &File,
    name: &[u16],
    access: u32,
    options: u32,
) -> io::Result<Option<File>> {
    // not known to old versions of Windows
    static ATTRIBUTES: AtomicU32 = AtomicU32::new(OBJ_DONT_REPARSE);
    let bytes = u16::try_from(name.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_ptr().cast_mut(),
    };
    loop {
        let attributes = ATTRIBUTES.load(Ordering::Relaxed);
        // SAFETY: plain data, the fields that matter are set below
        let mut object: OBJECT_ATTRIBUTES = unsafe { std::mem::zeroed() };
        object.Length = size_of::<OBJECT_ATTRIBUTES>() as u32;
        object.RootDirectory = parent.as_raw_handle();
        object.ObjectName = &name;
        object.Attributes = attributes;
        let mut handle = null_mut();
        // SAFETY: as above
        let mut status_block: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: every pointer is to a local that outlives the call, the
        // name's buffer is only read, and the parent handle is open
        let status = unsafe {
            NtOpenFile(
                &mut handle,
                access,
                &object,
                &mut status_block,
                FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_OPEN_REPARSE_POINT | options,
            )
        };
        if status >= 0 {
            // SAFETY: a fresh handle that nothing else owns
            return Ok(Some(unsafe { File::from_raw_handle(handle) }));
        }
        // (the Win32 code of this one reads as a lack of rights)
        if status == STATUS_DELETE_PENDING {
            return Ok(None);
        }
        // SAFETY: no preconditions
        let error = unsafe { RtlNtStatusToDosError(status) };
        match error {
            ERROR_INVALID_PARAMETER if attributes != 0 => ATTRIBUTES.store(0, Ordering::Relaxed),
            _ if walk::means_gone(error) => return Ok(None),
            _ => return Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
}

fn code(e: &io::Error) -> Option<u32> {
    e.raw_os_error().map(|c| c as u32)
}

/// [`remove_entry`], again while it fails with `busy`.
fn remove_retrying(parent: &File, name: &[u16], busy: u32, old: bool) -> io::Result<bool> {
    for _ in 1..MAX_RETRIES {
        match remove_entry(parent, name, old) {
            Err(e) if code(&e) == Some(busy) => std::thread::yield_now(),
            result => return result,
        }
    }
    remove_entry(parent, name, old)
}

/// Delete `name` in `parent` as the entry it is (a link as a link).
/// `false`: it was gone already. `old`: without POSIX delete.
fn remove_entry(parent: &File, name: &[u16], old: bool) -> io::Result<bool> {
    let Some(f) = open_relative(parent, name, DELETE, 0)? else {
        return Ok(false);
    };
    // the handle is closed on return, which is when the item goes
    match dispose(&f, old) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            drop(f);
            remove_read_only(parent, name, old, e)
        }
        Err(e) => Err(e),
    }
}

/// Without POSIX delete a read-only item is refused: clear the attribute and
/// try once more, and put it back if that fails too (the item is still there)
/// or the file has another name (a hard link). `first` is the answer when it
/// is not read-only, or is a link (never touched beyond its removal).
fn remove_read_only(parent: &File, name: &[u16], old: bool, first: io::Error) -> io::Result<bool> {
    let access = SYNCHRONIZE | DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES;
    let f = match open_relative(parent, name, access, FILE_SYNCHRONOUS_IO_NONALERT) {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(false),
        Err(_) => return Err(first),
    };
    let Ok((was, tag)) = attributes_and_tag(&f) else {
        return Err(first);
    };
    if walk::is_link(was, tag) || was & FILE_ATTRIBUTE_READONLY == 0 {
        return Err(first);
    }
    // (zero would mean "leave them")
    let cleared = match was & !FILE_ATTRIBUTE_READONLY {
        0 => FILE_ATTRIBUTE_NORMAL,
        rest => rest,
    };
    if set_attributes(&f, cleared).is_err() {
        return Err(first);
    }
    #[cfg(test)]
    CLEARED.with(|c| c.set(c.get() + 1));
    // asked before: a name marked for deletion may not be counted any more
    let other_names = !matches!(state(&f), Ok((_, 0 | 1)));
    let result = dispose(&f, old);
    if result.is_err() || other_names {
        let _ = set_attributes(&f, was);
    }
    result.map(|()| true)
}

/// Mark what `f` is open on for deletion: POSIX semantics where the file
/// system has them.
fn dispose(f: &File, old: bool) -> io::Result<()> {
    if !old {
        let info = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        match set_information(f, FileDispositionInfoEx, &info) {
            Err(e)
                if matches!(
                    code(&e),
                    Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
                ) => {}
            result => return result,
        }
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    set_information(f, FileDispositionInfo, &info)
}

/// The attributes of what `f` is open on; its times stay.
fn set_attributes(f: &File, attributes: u32) -> io::Result<()> {
    // SAFETY: plain data; a time of zero is left as it is
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    info.FileAttributes = attributes;
    set_information(f, FileBasicInfo, &info)
}

/// `info` must be the struct that goes with `class`.
fn set_information<T>(f: &File, class: FILE_INFO_BY_HANDLE_CLASS, info: &T) -> io::Result<()> {
    // SAFETY: a live handle, and a struct of the given size
    let ok = unsafe {
        SetFileInformationByHandle(
            f.as_raw_handle(),
            class,
            std::ptr::from_ref(info).cast(),
            size_of::<T>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn by_handle(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: plain data, filled in by the call; a live handle
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }
}

#[cfg(test)]
thread_local! {
    static CLEARED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// How often this thread cleared a read-only attribute since the last call.
#[cfg(test)]
pub(super) fn take_cleared() -> u32 {
    CLEARED.with(|c| c.replace(0))
}

/// [`remove_entry`] by path, for the tests.
#[cfg(test)]
pub(super) fn delete_path(path: &Path, old: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)?;
    let name: Vec<u16> = name.encode_wide().collect();
    remove_entry(&parent, &name, old).map(drop)
}
