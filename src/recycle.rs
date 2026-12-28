//! Deleting to the Recycle Bin of Windows, and never past it.
//!
//! Where a place has no bin (a network share, a `subst` drive), the Shell
//! deletes for good, says nothing and reports success, also with
//! `FOF_WANTNUKEWARNING` (measured on Windows 11; the `trash` crate passes
//! just that). But it tells a progress sink before each item whether that can
//! go to the bin, and stops when the sink says no.
//!
//! What is on a share or a mapped drive goes to the Shell like the rest: a
//! folder redirected to a share has a bin. What the Shell would not recycle
//! there stays, as do those that the file server does not even let be looked
//! at (some answer a bare "access denied"). The app asks whether to delete
//! such items for good ([`no_trash_items`]).
//!
//! Not known this way: an item larger than the bin takes. The Shell says of
//! one, too, that it can go there. Then it asks in a window of its own whether
//! to delete it for good, and hdir would wait for that (without
//! `FOF_WANTNUKEWARNING` it does not even ask). And of items that are too much
//! together the last push the first ones out of the bin, silently. So all are
//! measured before, against the limit that Windows keeps for the user and the
//! volume. (Measured on Windows Server 2025 with a limit of 100 MB.)
#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::i18n::t;

/// What became of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fate {
    /// The Shell did not come to it.
    Waiting,
    Recycled,
    /// It would have been deleted for good: it was not touched.
    Refused,
    /// The same for something in a folder that itself was to go to the bin.
    Part,
    /// The Shell says that it is done, but not that it is in the bin.
    Unseen,
    Failed(String),
}

impl Fate {
    fn result(self) -> Result<(), String> {
        let why = match self {
            Fate::Recycled => return Ok(()),
            Fate::Refused => may_have_no_trash(),
            Fate::Part => t(
                "폴더 안에 휴지통으로 갈 수 없는 것이 있어 멈춤. 폴더와 휴지통을 확인하세요",
                "Stopped: something in the folder cannot go to the trash. Look at the folder and the trash",
            ),
            Fate::Unseen => t(
                "휴지통에서 확인되지 않음: 아주 지워졌을 수 있음",
                "Not seen in the trash: it may be deleted for good",
            ),
            Fate::Waiting => t("지우지 않음", "Not deleted"),
            Fate::Failed(why) => return Err(why),
        };
        Err(why.into())
    }
}

/// The size of what is at `path`, with all that a folder holds, but only
/// until it is `enough`. Links are not followed. What cannot be read in a
/// folder is not counted.
///
/// Windows counts the same way: all files of a folder, and a sparse one with
/// the size that a program reads (measured).
fn size_until(path: &Path, enough: u64) -> Result<u64, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Ok(if meta.is_file() { meta.len() } else { 0 });
    }
    let (mut size, mut left) = (0u64, vec![path.to_path_buf()]);
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            // (Windows gives this with the list: no call for each file. It
            // may be behind for one that is being written)
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                left.push(entry.path());
            } else if meta.is_file() {
                size = size.saturating_add(meta.len());
            }
            if size >= enough {
                return Ok(size);
            }
        }
    }
    Ok(size)
}

/// How much the bin of a volume takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limit {
    pub volume: String,
    pub bytes: u64,
    /// Windows has not noted one: it is a part of the size of the volume.
    pub guessed: bool,
}

impl Limit {
    /// What Windows gives a new bin on a volume of `total` bytes: 10% of the
    /// first 40 GB and 5% of the rest (to the MB what it noted for three).
    fn guess(volume: String, total: u64) -> Limit {
        let first = total.min(40 << 30);
        Limit {
            volume,
            bytes: first / 10 + (total - first) / 20,
            guessed: true,
        }
    }

    fn text(&self) -> String {
        let size = self.bytes as f64 / f64::from(1 << 30);
        match self.guessed {
            true => crate::tr!(
                "한도를 몰라 {size:.1} GB로 추정",
                "limit not known, taken as {size:.1} GB"
            ),
            false => crate::tr!("한도 {size:.1} GB", "limit {size:.1} GB"),
        }
    }
}

/// What goes into the bins in one go, in one call or several: more than one
/// takes would push the first ones out again.
#[derive(Default)]
pub struct Load(HashMap<String, u64>);

impl Load {
    /// Does the item at `path` go in with the others?
    pub fn add(&mut self, path: &Path, limit: Limit) -> Result<(), String> {
        let size = size_until(path, limit.bytes)?;
        if size >= limit.bytes {
            return Err(crate::tr!(
                "휴지통에 넣기에는 너무 커서 그대로 둠({})",
                "Too large for the trash, and left as it was ({})",
                limit.text()
            ));
        }
        let text = limit.text();
        let others = self.0.entry(limit.volume).or_default();
        if others.saturating_add(size) >= limit.bytes {
            return Err(crate::tr!(
                "함께 지우는 것을 합치면 휴지통에 다 들어가지 않아 그대로 둠({text})",
                "Left as it was: with the others it is too much for the trash ({text})"
            ));
        }
        *others += size;
        Ok(())
    }
}

/// Why an item on a share or a mapped drive is left where it is, when it
/// cannot be had into a bin.
pub fn no_trash_on_network() -> String {
    t(
        "네트워크 위치라 Windows가 휴지통에 넣지 않음. 지우려면 Shift+F8(영구 삭제)",
        "Windows would not put this network item in the Recycle Bin. Shift+F8 deletes it for good",
    )
    .into()
}

/// [`no_trash_on_network`] with what stopped the item, so that a report
/// shows which step it was.
fn left_on_network(cause: &str) -> String {
    let label = t("원인", "cause");
    format!("{} ({label}: {cause})", no_trash_on_network())
}

/// The cause that [`left_on_network`] put into `why`.
pub fn network_cause(why: &str) -> Option<&str> {
    let rest = why.strip_prefix(&no_trash_on_network())?;
    let rest = rest.strip_prefix(" (")?.strip_suffix(')')?;
    rest.split_once(": ").map(|(_, cause)| cause)
}

/// The refusal of an item that could not go to a bin that may not be there;
/// the system's own words may follow it.
pub fn may_have_no_trash() -> &'static str {
    t(
        "휴지통으로 보내지 못해 그대로 둠. 이 디스크에는 휴지통이 없을 수 있음",
        "Not moved to the trash, and left as it was. This disk may have no trash",
    )
}

/// Was an item refused because there is no bin where it is? Nothing else
/// (in use, too large, cancelled, part of a folder) counts. (On another
/// computer [`what_fits`] counts a refusal of access so too.)
pub fn is_no_trash(why: &str) -> bool {
    why.starts_with(&no_trash_on_network()) || why.starts_with(may_have_no_trash())
}

/// Those of `results` that stayed only for want of a bin: the ones to ask
/// about deleting for good.
pub fn no_trash_items(results: &[(PathBuf, Result<(), String>)]) -> Vec<PathBuf> {
    let refused = results
        .iter()
        .filter(|(_, result)| result.as_ref().is_err_and(|why| is_no_trash(why)));
    refused.map(|(path, _)| path.clone()).collect()
}

/// Why an item could not be given its `exact` name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unfit {
    /// The way to it could not be followed.
    Lost(ErrorKind, String),
    /// Its name is not one for the Shell.
    Name(String),
}

/// Give `shell` those of `paths` that are fit for it, by their `exact` names
/// and with the `limit` of the bin there. An answer for each.
///
/// Of what is on a `remote` drive, as named or as found, the answers that
/// come to "Windows would not recycle it" are [`no_trash_on_network`] with
/// their cause: the way that could not be followed, the sink's no, access
/// denied. A limit that cannot be had there stops nothing: the sink decides.
fn what_fits(
    paths: &[PathBuf],
    load: &mut Load,
    remote: impl Fn(&Path) -> bool,
    exact: impl Fn(&Path) -> Result<PathBuf, Unfit>,
    limit: impl Fn(&Path) -> Result<Option<Limit>, String>,
    shell: impl FnOnce(&[PathBuf]) -> Vec<Result<(), String>>,
) -> Vec<(PathBuf, Result<(), String>)> {
    let checked = paths.iter().map(|path| {
        let far = remote(path);
        let path = match exact(path) {
            Ok(path) => path,
            // (what is gone is not something Windows would not recycle)
            Err(Unfit::Lost(kind, why)) if far && kind != ErrorKind::NotFound => {
                return (far, Err(left_on_network(&why)));
            }
            Err(Unfit::Lost(_, why) | Unfit::Name(why)) => return (far, Err(why)),
        };
        // (a link on the way may lead to a share)
        let far = far || remote(&path);
        let fits = match limit(&path) {
            Ok(Some(limit)) => load.add(&path, limit),
            Ok(None) => Ok(()),
            Err(_) if far => Ok(()),
            Err(why) => Err(why),
        };
        (far, fits.map(|()| path))
    });
    let checked: Vec<(bool, Result<PathBuf, String>)> = checked.collect();
    let good = checked.iter().filter_map(|(_, path)| path.as_ref().ok());
    let good: Vec<PathBuf> = good.cloned().collect();
    let mut done = shell(&good).into_iter();
    let answers = checked.into_iter().map(|(far, path)| {
        let answer = path.and_then(|_| done.next().expect("one for each"));
        answer.map_err(|why| match far && would_not_recycle(&why) {
            true => left_on_network(&why),
            false => why,
        })
    });
    paths.iter().cloned().zip(answers).collect()
}

/// Is this answer of the Shell that the item does not go to a bin: the sink
/// stopped it, or access was denied (`E_ACCESSDENIED`, as the text of a
/// Windows error ends, or all of it for one without words)?
fn would_not_recycle(why: &str) -> bool {
    why == may_have_no_trash() || why.contains("0x80070005")
}

/// Is the Shell going to move the item to the bin? (`dwFlags` of
/// `PreDeleteItem`; `TSF_DELETE_RECYCLE_IF_POSSIBLE`.)
fn goes_to_the_bin(flags: u32) -> bool {
    flags & 0x80 != 0
}

/// Listens to one call of the Shell.
struct Watch {
    /// The items as the Shell names them, and what became of each.
    items: Vec<(String, Fate)>,
    /// The one the Shell is at.
    now: Option<usize>,
}

impl Watch {
    fn find(&self, name: &str) -> Option<usize> {
        // (nothing else tells an item from a file in one)
        self.items.iter().position(|(item, _)| item == name)
    }

    /// Before an item, or a file in one, is deleted: may it be?
    fn before(&mut self, name: &str, flags: u32) -> bool {
        let item = self.find(name);
        self.now = item.or(self.now);
        let fine = goes_to_the_bin(flags);
        let open = |now: &usize| self.items[*now].1 == Fate::Waiting;
        if let Some(now) = self.now.filter(|now| !fine && open(now)) {
            self.items[now].1 = if item.is_some() {
                Fate::Refused
            } else {
                Fate::Part
            };
        }
        fine
    }

    /// After it. `in_the_bin`: the Shell named what is there now.
    fn after(&mut self, name: &str, failed: Option<String>, in_the_bin: bool) {
        let Some(item) = self.find(name) else {
            return;
        };
        let fate = &mut self.items[item].1;
        if *fate == Fate::Waiting {
            *fate = match failed {
                Some(why) => Fate::Failed(why),
                None if in_the_bin => Fate::Recycled,
                None => Fate::Unseen,
            };
        }
    }
}

/// Have `shell` delete all of `paths`: it stops at the first that is refused,
/// so what it did not come to is given to it again. `shell` fills in the
/// names of the items it gets, and what it cannot even name.
fn all(
    paths: &[PathBuf],
    mut shell: impl FnMut(&[&Path], &Rc<RefCell<Watch>>) -> Result<(), String>,
) -> Vec<Result<(), String>> {
    let mut fates = vec![Fate::Waiting; paths.len()];
    loop {
        let waiting = (0..paths.len()).filter(|&i| fates[i] == Fate::Waiting);
        let waiting: Vec<usize> = waiting.collect();
        let Some(&first) = waiting.first() else {
            break;
        };
        let now: Vec<&Path> = waiting.iter().map(|&i| &*paths[i]).collect();
        let watch = Rc::new(RefCell::new(Watch {
            items: vec![(String::new(), Fate::Waiting); now.len()],
            now: None,
        }));
        let ended = shell(&now, &watch);
        for (&i, (_, fate)) in waiting.iter().zip(&watch.borrow().items) {
            fates[i] = fate.clone();
        }
        // what lies beside a refused one is on the same disk
        for &i in &waiting {
            let beside =
                |&k: &usize| fates[k] == Fate::Refused && paths[k].parent() == paths[i].parent();
            if fates[i] == Fate::Waiting && waiting.iter().any(beside) {
                fates[i] = Fate::Refused;
            }
        }
        if waiting.iter().all(|&i| fates[i] == Fate::Waiting) {
            // (each round settles one at least: this ends)
            match ended {
                Err(why) => fates[first] = Fate::Failed(why),
                Ok(()) => waiting.iter().for_each(|&i| fates[i] = Fate::Unseen),
            }
        }
    }
    fates.into_iter().map(Fate::result).collect()
}

/// Windows reads `nul`, `CON` or `nul.txt` as a device wherever it lies, not
/// as the file of that name (which WSL can make).
fn no_device(path: &Path) -> Result<(), String> {
    let device = path.iter().find(|part| {
        let part = part.to_str();
        part.is_some_and(crate::platform::part_is_device)
    });
    match device {
        None => Ok(()),
        Some(name) => Err(crate::tr!(
            "Windows가 장치로 읽는 이름이라 휴지통에 넣지 않음: {}",
            "Not moved to the trash, Windows reads the name as a device: {}",
            name.to_string_lossy()
        )),
    }
}

/// `path` as the Shell reads it: `canonicalize` gives `\\?\C:\x` and
/// `\\?\UNC\server\share`, which it does not take.
fn for_the_shell(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.into();
    };
    if let Some(share) = rest.strip_prefix(r"UNC\") {
        return format!(r"\\{share}");
    }
    match rest.as_bytes() {
        [_, b':', ..] => rest.into(),
        _ => path.into(),
    }
}

#[cfg(windows)]
pub use win::{limit, recycle};

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_UI, FOF_WANTNUKEWARNING, FileOperation, IFileOperation,
        IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
        SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING,
    };
    use windows_core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

    use super::{Fate, Limit, Load, Unfit, Watch, all, for_the_shell, no_device, what_fits};
    use crate::i18n::t;

    /// COM on this thread, as the `trash` crate starts it too.
    struct Com;

    impl Com {
        fn start() -> Result<Com> {
            // SAFETY: no pointers; undone in `drop`.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
            Ok(Com)
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: goes with the call in `start`, on the same thread.
            unsafe { CoUninitialize() }
        }
    }

    /// The Shell's name for `item`.
    fn name_of(item: &IShellItem) -> Result<String> {
        // SAFETY: the name is the caller's, and is let go once it is copied.
        unsafe {
            let name = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?;
            let text = String::from_utf16_lossy(name.as_wide());
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(text)
        }
    }

    fn name_in(item: &Ref<IShellItem>) -> String {
        let item = item.as_ref();
        item.and_then(|item| name_of(item).ok()).unwrap_or_default()
    }

    // (it is called on this thread alone)
    #[implement(IFileOperationProgressSink, Agile = false)]
    struct Sink(Rc<RefCell<Watch>>);

    impl IFileOperationProgressSink_Impl for Sink_Impl {
        fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Result<()> {
            let name = name_in(&item);
            match self.0.borrow_mut().before(&name, flags) {
                true => Ok(()),
                false => Err(E_ABORT.into()),
            }
        }
        fn PostDeleteItem(
            &self,
            _: u32,
            item: Ref<IShellItem>,
            ended: HRESULT,
            in_the_bin: Ref<IShellItem>,
        ) -> Result<()> {
            let name = name_in(&item);
            let failed = ended.is_err();
            let failed = failed.then(|| windows_core::Error::from(ended).to_string());
            let there = !in_the_bin.is_null();
            self.0.borrow_mut().after(&name, failed, there);
            Ok(())
        }
        fn StartOperations(&self) -> Result<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> Result<()> {
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> Result<()> {
            Ok(())
        }
        fn PostMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> Result<()> {
            Ok(())
        }
        fn PostCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostNewItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
            Ok(())
        }
        fn ResetTimer(&self) -> Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> Result<()> {
            Ok(())
        }
    }

    /// Move each of `paths` to the Recycle Bin. What cannot go there is not
    /// deleted. Blocking.
    /// `load`: what went before in the same run.
    pub fn recycle(
        paths: &[PathBuf],
        load: &mut Load,
    ) -> Vec<(PathBuf, std::result::Result<(), String>)> {
        what_fits(
            paths,
            load,
            crate::platform::on_another_computer,
            exact,
            limit,
            recycle_exact,
        )
    }

    /// How many bytes the bin for `path` takes. Windows notes it for the user
    /// when it makes the bin: before that it is guessed. None for a volume
    /// without a name: shares and mapped drives are such, so nothing is
    /// measured there.
    pub fn limit(path: &Path) -> std::result::Result<Option<Limit>, String> {
        let unknown = || {
            t(
                "휴지통의 한도를 알 수 없어 그대로 둠",
                "Left as it was: how much the trash takes is not known",
            )
            .to_string()
        };
        let root = path.parent().and_then(root).ok_or_else(unknown)?;
        let Some(volume) = volume(&root) else {
            return Ok(None);
        };
        if let Some(bytes) = noted(&volume) {
            return Ok(Some(Limit {
                volume,
                bytes,
                guessed: false,
            }));
        }
        let total = space(&root).ok_or_else(unknown)?;
        Ok(Some(Limit::guess(volume, total)))
    }

    /// The limit in the properties of the Recycle Bin.
    fn noted(volume: &str) -> Option<u64> {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
        };
        let key = HSTRING::from(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{volume}"
        ));
        let (mut megabytes, mut size) = (0u32, 4u32);
        // SAFETY: both names end in a NUL, `size` is the size of the number,
        // and nothing else than a number of that size is taken.
        let ended = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                windows_sys::w!("MaxCapacity"),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut megabytes).cast(),
                &mut size,
            )
        };
        (ended == 0).then_some(u64::from(megabytes) << 20)
    }

    /// The root of the volume that `folder` lies on, with a NUL at its end.
    pub(super) fn root(folder: &Path) -> Option<Vec<u16>> {
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
        let folder = HSTRING::from(folder);
        let mut root = vec![0u16; folder.len() + 2];
        // SAFETY: `folder` ends in a NUL, and the length is that of `root`.
        let found =
            unsafe { GetVolumePathNameW(folder.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        let end = root.iter().position(|&unit| unit == 0)?;
        root.truncate(end + 1);
        (found != 0).then_some(root)
    }

    /// The name of the volume at `root`: `{dc30e11f-…}`.
    pub(super) fn volume(root: &[u16]) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
        debug_assert_eq!(root.last(), Some(&0));
        let mut name = [0u16; 64];
        // SAFETY: `root` ends in a NUL, and the length is that of `name`.
        let found = unsafe {
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        };
        let end = name.iter().position(|&unit| unit == 0)?;
        let name = String::from_utf16(&name[..end]).ok();
        let name = name.filter(|_| found != 0)?;
        let name = name.strip_prefix(r"\\?\Volume")?;
        Some(name.trim_end_matches('\\').into())
    }

    /// All bytes of the volume at `root`.
    pub(super) fn space(root: &[u16]) -> Option<u64> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        debug_assert_eq!(root.last(), Some(&0));
        let mut total = 0u64;
        // SAFETY: `root` ends in a NUL, and only `total` is written.
        let found = unsafe {
            GetDiskFreeSpaceExW(
                root.as_ptr(),
                std::ptr::null_mut(),
                &mut total,
                std::ptr::null_mut(),
            )
        };
        (found != 0 && total > 0).then_some(total)
    }

    /// Where `path` is. The folder is followed, the item itself is not: it
    /// may be a link.
    fn exact(path: &Path) -> std::result::Result<PathBuf, Unfit> {
        // (first: `absolute` may make another path of such a name)
        no_device(path).map_err(Unfit::Name)?;
        let path = std::path::absolute(path).map_err(|e| Unfit::Name(e.to_string()))?;
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(Unfit::Name(t("드라이브 전체임", "a whole drive").into()));
        };
        let folder =
            crate::permdel::final_path(folder).map_err(|e| Unfit::Lost(e.kind(), e.to_string()))?;
        let path = folder.join(name);
        // (the Shell would take the look-alike)
        crate::platform::plain_only(&path).map_err(Unfit::Name)?;
        if path.to_str().is_none() {
            // (and with one in the bin that cannot be listed any more)
            return Err(Unfit::Name(
                t(
                    "이름이 올바른 유니코드가 아니어서 휴지통에 넣지 않음",
                    "Not moved to the trash: the name is no valid Unicode",
                )
                .into(),
            ));
        }
        Ok(path)
    }

    /// The same for paths that are taken as they are.
    pub(super) fn recycle_exact(paths: &[PathBuf]) -> Vec<std::result::Result<(), String>> {
        // (first, so that it ends last)
        let _com = match Com::start() {
            Ok(com) => com,
            Err(e) => return paths.iter().map(|_| Err(e.to_string())).collect(),
        };
        all(paths, |paths, watch| {
            run(paths, watch).map_err(|e| e.to_string())
        })
    }

    fn item(path: &Path) -> Result<(IShellItem, String)> {
        let name = HSTRING::from(for_the_shell(&path.to_string_lossy()));
        // SAFETY: `name` ends in a NUL and lives until the call is over.
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(&name, None) }?;
        let name = name_of(&item)?;
        Ok((item, name))
    }

    fn run(paths: &[&Path], watch: &Rc<RefCell<Watch>>) -> Result<()> {
        // SAFETY: COM runs on this thread (`Com`), and all that is made here
        // is let go before that ends.
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING)?;
            let sink: IFileOperationProgressSink = Sink(Rc::clone(watch)).into();
            // (without the sink nothing would hold the Shell back)
            let cookie = op.Advise(&sink)?;
            let mut some = false;
            for (i, path) in paths.iter().enumerate() {
                let found = item(path).and_then(|(item, name)| {
                    op.DeleteItem(&item, None)?;
                    Ok(name)
                });
                let slot = &mut watch.borrow_mut().items[i];
                match found {
                    Ok(name) => {
                        slot.0 = name;
                        some = true;
                    }
                    Err(e) => slot.1 = Fate::Failed(e.to_string()),
                }
            }
            let ended = match some {
                true => op.PerformOperations(),
                false => Ok(()),
            };
            let _ = op.Unadvise(cookie);
            ended
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_shell_recycles_goes() {
        // as measured: a drive with a bin, one without, a file in a folder
        assert!(goes_to_the_bin(0x282));
        assert!(!goes_to_the_bin(0x202));
        assert!(!goes_to_the_bin(0x2));
    }

    #[test]
    fn what_the_bin_cannot_take_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let (file, dir) = (tmp.path().join("a"), tmp.path().join("d"));
        std::fs::write(&file, [0; 100]).unwrap();
        std::fs::create_dir_all(dir.join("in/deep")).unwrap();
        for name in ["x", "in/y", "in/deep/z"] {
            std::fs::write(dir.join(name), [0; 40]).unwrap();
        }
        for (path, size) in [(&file, 100), (&dir, 120)] {
            assert_eq!(size_until(path, u64::MAX), Ok(size));
            assert_eq!(Load::default().add(path, takes(size + 1)), Ok(()));
            for limit in [size, size - 1, 0] {
                let said = Load::default().add(path, takes(limit)).unwrap_err();
                assert!(said.contains("너무 커서"), "{said}");
            }
        }
        assert!(
            size_until(&dir, 40).unwrap() < 120,
            "it goes on for nothing"
        );
        // what cannot be measured does not go
        assert!(size_until(&tmp.path().join("none"), 1).is_err());
        assert!(
            Load::default()
                .add(&tmp.path().join("none"), takes(9))
                .is_err()
        );
    }

    fn takes(bytes: u64) -> Limit {
        Limit {
            volume: "v".into(),
            bytes,
            guessed: false,
        }
    }

    #[test]
    fn the_limit_is_told_and_that_it_is_a_guess() {
        let limit = Limit::guess("v".into(), 100 << 30);
        assert_eq!((limit.bytes, limit.guessed), (7 << 30, true));
        assert!(limit.text().contains("7.0 GB로 추정"));
        // as Windows noted them, in MB
        for (total, noted) in [
            (509_719_080_960, 0x66f1),
            (160_939_618_304, 0x25fa),
            (161_059_172_352, 0x25ff),
        ] {
            assert_eq!(Limit::guess("v".into(), total).bytes >> 20, noted);
        }
        assert_eq!(takes(3 << 29).text(), "한도 1.5 GB");
    }

    /// The Shell's answer on a share that refuses the user.
    const DENIED: &str = "Access is denied. (0x80070005)";

    /// Everything under `/far` lies on another computer.
    fn far(path: &Path) -> bool {
        path.starts_with("/far")
    }

    /// A folder redirected to a share has a bin: the Shell is asked.
    #[test]
    fn what_is_far_away_and_has_a_bin_is_recycled_not_offered() {
        let paths = [
            "/far/Documents/a b.txt",
            "/far/Desktop/한글 '문서' \"1\".txt",
        ];
        let paths = paths.map(PathBuf::from);
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, paths);
            vec![Ok(()); 2]
        };
        let exact = |path: &Path| Ok(path.to_path_buf());
        let limit = |_: &Path| Ok(None);
        let done = what_fits(&paths, &mut Load::default(), far, exact, limit, shell);
        assert!(done.iter().all(|(_, result)| result.is_ok()), "{done:?}");
        assert!(no_trash_items(&done).is_empty());
    }

    #[test]
    fn what_windows_would_not_recycle_far_away_is_offered() {
        let paths = [
            "/far/lost 한글",
            "/far/sink 'a'",
            "/far/denied",
            "/here/link/into the share",
            "/far/busy",
            "/far/nul",
        ]
        .map(PathBuf::from);
        let exact = |path: &Path| match path {
            _ if path.ends_with("lost 한글") => Err(Unfit::Lost(
                ErrorKind::PermissionDenied,
                "os error 5".into(),
            )),
            _ if path.ends_with("nul") => Err(Unfit::Name("a device".into())),
            _ if path.starts_with("/here/link") => Ok(PathBuf::from("/far/target")),
            _ => Ok(path.to_path_buf()),
        };
        let limit = |_: &Path| Ok(None);
        let shell = |got: &[PathBuf]| {
            assert_eq!(got.len(), 4, "{got:?}");
            vec![
                Fate::Refused.result(),
                Err(DENIED.into()),
                Err(DENIED.into()),
                Err("in use (0x80070020)".into()),
            ]
        };
        let done = what_fits(&paths, &mut Load::default(), far, exact, limit, shell);
        assert!(done.iter().map(|(path, _)| path).eq(&paths));
        // each says what stopped it
        let sink = may_have_no_trash();
        for ((path, result), cause) in done.iter().zip(["os error 5", sink, DENIED, DENIED]) {
            let said = result.as_ref().unwrap_err();
            let label = t("원인", "cause");
            let want = format!("{} ({label}: {cause})", no_trash_on_network());
            assert_eq!(*said, want, "{path:?}");
            assert_eq!(network_cause(said), Some(cause));
        }
        assert_eq!(done[4].1, Err("in use (0x80070020)".into()));
        assert_eq!(done[5].1, Err("a device".into()));
        assert_eq!(no_trash_items(&done), paths[..4]);
        for why in [no_trash_on_network(), "in use".into()] {
            assert_eq!(network_cause(&why), None);
        }
    }

    /// As for a redirected share: the sink decides.
    #[test]
    fn a_share_whose_limit_is_not_to_be_had_still_goes_to_the_shell() {
        let paths = ["/far/a b", "/far/한글 '문서'"].map(PathBuf::from);
        let exact = |path: &Path| Ok(path.to_path_buf());
        let limit = |_: &Path| Err("not known".to_string());
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, paths);
            vec![Ok(()); 2]
        };
        let done = what_fits(&paths, &mut Load::default(), far, exact, limit, shell);
        assert!(done.iter().all(|(_, result)| result.is_ok()), "{done:?}");
        assert!(no_trash_items(&done).is_empty());
    }

    /// Without a text of its own a Windows error is the bare code.
    #[test]
    fn access_denied_is_known_with_and_without_words() {
        assert!(would_not_recycle(DENIED));
        assert!(would_not_recycle("0x80070005"));
        assert!(!would_not_recycle("in use (0x80070020)"));
    }

    /// A folder that is gone is not one that Windows would not recycle.
    #[test]
    fn what_is_gone_far_away_is_not_offered() {
        let paths = ["/far/gone 한글/a 'b'", "/far/shut/c"].map(PathBuf::from);
        let exact = |path: &Path| {
            Err(match path.ends_with("c") {
                true => Unfit::Lost(ErrorKind::PermissionDenied, "shut".into()),
                false => Unfit::Lost(ErrorKind::NotFound, "final path: gone".into()),
            })
        };
        let limit = |_: &Path| Ok(None);
        let shell = |got: &[PathBuf]| {
            assert!(got.is_empty(), "{got:?}");
            vec![]
        };
        let done = what_fits(&paths, &mut Load::default(), far, exact, limit, shell);
        assert_eq!(done[0].1, Err("final path: gone".into()));
        assert_eq!(done[1].1, Err(left_on_network("shut")));
        assert_eq!(no_trash_items(&done), paths[1..]);
    }

    #[test]
    fn a_local_refusal_of_access_is_not_offered() {
        let paths = ["/here/lost", "/here/limit", "/here/denied 한글"].map(PathBuf::from);
        let exact = |path: &Path| match path.ends_with("lost") {
            true => Err(Unfit::Lost(ErrorKind::PermissionDenied, DENIED.into())),
            false => Ok(path.to_path_buf()),
        };
        let limit = |path: &Path| match path.ends_with("limit") {
            true => Err("not known".to_string()),
            false => Ok(None),
        };
        let shell = |_: &[PathBuf]| vec![Err(DENIED.into())];
        let done = what_fits(&paths, &mut Load::default(), far, exact, limit, shell);
        let got: Vec<&str> = done
            .iter()
            .map(|(_, result)| result.as_ref().unwrap_err().as_str())
            .collect();
        assert_eq!(got, [DENIED, "not known", DENIED]);
        assert!(no_trash_items(&done).is_empty());
    }

    #[test]
    fn only_what_stayed_for_want_of_a_bin_is_offered_for_deleting() {
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let shell = Fate::Refused.result().unwrap_err();
                let away = crate::trash::system_error("os error 13", true);
                let results = [
                    ("/n/set up.dmg", Err(no_trash_on_network())),
                    ("/s/한글 '문서'.txt", Err(shell)),
                    ("/a/b", Err(away)),
                    ("/big", Load::default().add(Path::new("."), takes(0))),
                    ("/part", Fate::Part.result()),
                    ("/unseen", Fate::Unseen.result()),
                    ("/busy", Err("in use".into())),
                    ("/other", Err(crate::trash::system_error("x", false))),
                    ("/cancel", Err(crate::trash::finder_cancelled_msg().into())),
                    ("/gone", Ok(())),
                ]
                .map(|(path, result)| (PathBuf::from(path), result));
                assert_eq!(
                    no_trash_items(&results),
                    ["/n/set up.dmg", "/s/한글 '문서'.txt", "/a/b"].map(PathBuf::from)
                );
            });
        }
    }

    #[test]
    fn the_network_message_names_the_way_out() {
        for (lang, has) in [
            (crate::i18n::Lang::Ko, "Windows가 휴지통에 넣지 않음"),
            (crate::i18n::Lang::En, "would not put"),
        ] {
            crate::i18n::with_lang(lang, || {
                let said = no_trash_on_network();
                assert!(said.contains(has) && said.contains("Shift+F8"), "{said}");
                assert!(!said.contains("없") && !said.contains("no trash"), "{said}");
            });
        }
    }

    /// The bin holds the last ones, and lets the first ones go for them.
    #[test]
    fn all_that_goes_at_once_has_to_fit() {
        let tmp = tempfile::tempdir().unwrap();
        let on = |name: &str| tmp.path().join(name);
        for (name, size) in [("a", 60), ("b", 60), ("c", 30), ("d", 60), ("e", 10)] {
            std::fs::write(on(name), vec![0; size]).unwrap();
        }
        let paths = ["a", "b", "c", "d", "e"].map(on);
        // `d` lies on another volume
        let limit = |path: &Path| match path.ends_with("d") {
            true => Ok(Some(Limit::guess("w".into(), 2000))),
            false => Ok(Some(takes(100))),
        };
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, ["a", "c", "d"].map(on));
            vec![Ok(()); 3]
        };
        let mut load = Load::default();
        let done = what_fits(
            &paths,
            &mut load,
            |_| false,
            |path| Ok(path.into()),
            limit,
            shell,
        );
        let ok: Vec<bool> = done.iter().map(|(_, result)| result.is_ok()).collect();
        // (with `e` it would be just the limit)
        assert_eq!(ok, [true, false, true, true, false]);
        assert!(done[1].1.as_ref().unwrap_err().contains("함께 지우는"));
        // and with what went in the call before
        let shell = |got: &[PathBuf]| vec![Ok(()); got.len()];
        let one = &paths[4..];
        let done = what_fits(
            one,
            &mut load,
            |_| false,
            |path| Ok(path.into()),
            limit,
            shell,
        );
        assert!(done[0].1.is_err());
        let done = what_fits(
            one,
            &mut Load::default(),
            |_| false,
            |path| Ok(path.into()),
            limit,
            shell,
        );
        assert_eq!(done[0].1, Ok(()));
        // a share: the Shell is asked, and nothing is measured
        let gone = [on("not there")];
        let done = what_fits(
            &gone,
            &mut load,
            |_| false,
            |path| Ok(path.into()),
            |_| Ok(None),
            shell,
        );
        assert_eq!(done[0].1, Ok(()));
        // not to be known: nothing goes
        let none = |_: &Path| Err("not known".to_string());
        let done = what_fits(
            &paths,
            &mut Load::default(),
            |_| false,
            |path| Ok(path.into()),
            none,
            shell,
        );
        assert!(done.iter().all(|(_, result)| result.is_err()));
    }

    /// The Shell must not even see it: it would say yes.
    #[test]
    fn the_shell_does_not_get_what_is_too_large() {
        let tmp = tempfile::tempdir().unwrap();
        let on = |name: &str| tmp.path().join(name);
        for (name, size) in [("a", 10), ("large", 100), ("b", 10), ("used", 10)] {
            std::fs::write(on(name), vec![0; size]).unwrap();
        }
        let paths = ["a", "large", "odd", "b", "used"].map(on);
        let exact = |path: &Path| match path.ends_with("odd") {
            true => Err(Unfit::Name("odd".into())),
            false => Ok(path.to_path_buf()),
        };
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, ["a", "b", "used"].map(on));
            vec![Ok(()), Ok(()), Err("in use".into())]
        };
        let done = what_fits(
            &paths,
            &mut Load::default(),
            |_| false,
            exact,
            |_| Ok(Some(takes(100))),
            shell,
        );
        assert!(done.iter().map(|(path, _)| path).eq(&paths));
        let of = |i: usize| done[i].1.as_ref().map_err(String::as_str);
        assert_eq!((of(0), of(3)), (Ok(&()), Ok(&())));
        assert!(of(1).unwrap_err().contains("너무 커서"));
        assert_eq!((of(2), of(4)), (Err("odd"), Err("in use")));
    }

    #[cfg(unix)]
    #[test]
    fn what_a_link_leads_to_is_not_counted() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), [0; 100]).unwrap();
        let dir = tmp.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        for to in ["../a", ".."] {
            std::os::unix::fs::symlink(to, dir.join(format!("to{}", to.len()))).unwrap();
        }
        assert_eq!(size_until(&dir, u64::MAX), Ok(0));
    }

    #[cfg(windows)]
    #[test]
    fn what_a_junction_leads_to_is_not_counted() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, all) = (tmp.path().join("d"), tmp.path().join("all"));
        for dir in [&dir, &all] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(dir.join("a"), [0; 100]).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&all.join("to"), &dir])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert_eq!(size_until(&all, u64::MAX), Ok(0));
    }

    /// The name is the one under which Windows keeps the limit. (Whether it
    /// has one here is not asked: a new user has no bin.)
    #[cfg(windows)]
    #[test]
    fn a_folder_has_a_volume_and_a_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let of = |path: &Path| win::root(path).and_then(|root| win::volume(&root));
        let plain = of(tmp.path()).unwrap();
        assert!(plain.starts_with('{') && plain.ends_with('}'), "{plain}");
        assert_eq!(plain.len(), 38);
        let exact = tmp.path().canonicalize().unwrap();
        assert_eq!(of(&exact), Some(plain.clone()));
        let total = win::space(&win::root(&exact).unwrap()).unwrap();
        let limit = win::limit(&exact.join("a")).unwrap().unwrap();
        assert_eq!(limit.volume, plain);
        assert!(0 < limit.bytes && limit.bytes <= total, "{limit:?}");
        // there is no such place
        assert!(win::limit(Path::new(r"\\?\UNC\no.invalid\x\a")).is_err());
    }

    /// A shell for which `flags` and `ends` say what happens to each path.
    fn played(
        paths: &[&str],
        flags: impl Fn(&str) -> u32,
        ends: impl Fn(&str) -> (Option<String>, bool),
    ) -> (Vec<Result<(), String>>, usize) {
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let mut calls = 0;
        let done = all(&paths, |paths, watch| {
            calls += 1;
            let names = paths.iter().map(|p| p.to_string_lossy().into_owned());
            let names: Vec<String> = names.collect();
            for (slot, name) in watch.borrow_mut().items.iter_mut().zip(&names) {
                slot.0.clone_from(name);
            }
            for name in &names {
                if !watch.borrow_mut().before(name, flags(name)) {
                    watch.borrow_mut().after(name, Some("abort".into()), false);
                    return Err("aborted".into());
                }
                let (failed, there) = ends(name);
                watch.borrow_mut().after(name, failed, there);
            }
            Ok(())
        });
        (done, calls)
    }

    #[test]
    fn each_item_has_its_own_answer() {
        let ends = |name: &str| match name {
            "d/used" => (Some("in use".into()), false),
            "d/huge" => (None, false),
            _ => (None, true),
        };
        let all = ["d/a", "d/used", "d/huge", "d/b"];
        let (done, calls) = played(&all, |_| 0x282, ends);
        assert_eq!(
            (&done[0], &done[1], calls),
            (&Ok(()), &Err("in use".into()), 1)
        );
        // the Shell says that all went well, and one is not in the bin
        assert!(done[2].as_ref().unwrap_err().contains("아주 지워졌을 수"));
        assert_eq!(done[3], Ok(()));
    }

    #[test]
    fn what_comes_after_a_refused_one_still_goes() {
        let flags = |name: &str| if name.starts_with("s/") { 0x202 } else { 0x282 };
        let (done, calls) = played(&["s/a", "d/a", "s/b", "d/b"], flags, |_| (None, true));
        for i in [0, 2] {
            let why = done[i].as_ref().unwrap_err();
            assert!(why.contains("그대로 둠"), "{why}");
        }
        assert!(done[1].is_ok() && done[3].is_ok());
        // (the other one of that disk is not tried)
        assert_eq!(calls, 2);
    }

    /// In a folder that goes to the bin, one file would not.
    #[test]
    fn a_folder_that_went_in_part_is_not_called_untouched() {
        let mut watch = Watch {
            items: vec![("d".into(), Fate::Waiting), ("e".into(), Fate::Waiting)],
            now: None,
        };
        assert!(watch.before("d", 0x282));
        watch.after("d/x", None, true);
        assert!(!watch.before("d/y", 0x2));
        watch.after("d", Some("abort".into()), false);
        assert_eq!(watch.items[0].1, Fate::Part);
        assert_eq!(watch.items[1].1, Fate::Waiting);
        // what is in the bin stays so, whatever is told later
        assert!(watch.before("e", 0x282));
        watch.after("e", None, true);
        assert!(!watch.before("e/x", 0x2));
        assert_eq!(watch.items[1].1, Fate::Recycled);
    }

    /// A shell that never comes to an item, or never names one.
    #[test]
    fn it_ends_when_the_shell_does_nothing() {
        let paths = ["a", "b"].map(PathBuf::from);
        let done = all(&paths, |_, _| Err("no".into()));
        assert_eq!(done, [Err("no".into()), Err("no".into())]);
        assert!(all(&paths, |_, _| Ok(())).iter().all(Result::is_err));
    }

    #[test]
    fn a_device_is_no_file() {
        for name in ["d/nul", "d/CON", "d/nul.txt", "aux/a", "d/com1.tar.gz"] {
            let said = no_device(Path::new(name)).unwrap_err();
            assert!(said.contains("장치"), "{name}: {said}");
        }
        for name in ["d/null", "d/console.txt", "d/a.nul", "d/com10"] {
            assert_eq!(no_device(Path::new(name)), Ok(()), "{name}");
        }
        // it is asked before anything goes
        #[cfg(windows)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let done = win::recycle(
                &[tmp.path().join("nul"), tmp.path().join("con.txt")],
                &mut Load::default(),
            );
            assert!(done.iter().all(|(_, r)| r.is_err()), "{done:?}");
        }
    }

    #[test]
    fn the_shell_gets_plain_paths() {
        for (path, shell) in [
            (r"\\?\C:\a\한글 b", r"C:\a\한글 b"),
            (r"\\?\UNC\host\share\a", r"\\host\share\a"),
            (r"\\host\share\a", r"\\host\share\a"),
            (r"C:\a", r"C:\a"),
            (r"\\?\Volume{1}\a", r"\\?\Volume{1}\a"),
        ] {
            assert_eq!(for_the_shell(path), shell);
        }
    }

    /// A drive that `subst` made has no bin, wherever its folder is.
    #[cfg(windows)]
    struct Drive(char);

    #[cfg(windows)]
    impl Drive {
        fn at(folder: &std::path::Path) -> Drive {
            let free = |c: &char| !std::path::Path::new(&format!("{c}:\\")).exists();
            for c in ('H'..='Z').rev().filter(free) {
                let mut subst = std::process::Command::new("subst");
                // (it fails for a letter that another has taken meanwhile)
                if subst
                    .arg(format!("{c}:"))
                    .arg(folder)
                    .output()
                    .unwrap()
                    .status
                    .success()
                {
                    return Drive(c);
                }
            }
            panic!("no free letter");
        }
    }

    #[cfg(windows)]
    impl Drop for Drive {
        fn drop(&mut self) {
            let mut subst = std::process::Command::new("subst");
            let _ = subst.arg(format!("{}:", self.0)).arg("/d").output();
        }
    }

    /// Nothing here reaches a bin: all of it is refused.
    #[cfg(windows)]
    #[test]
    fn without_a_bin_nothing_is_deleted() {
        // (made before the drive: it goes after that)
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        std::fs::create_dir_all(d.join("dir/deep")).unwrap();
        for name in ["한글 a", "b", "dir/x", "dir/deep/y"] {
            std::fs::write(d.join(name), "mine").unwrap();
        }
        let drive = Drive::at(d);
        let on = |name: &str| std::path::PathBuf::from(format!("{}:\\{name}", drive.0));
        for paths in [
            vec![on("한글 a")],
            vec![on("dir")],
            vec![on("b"), on("dir")],
        ] {
            for said in win::recycle_exact(&paths) {
                let said = said.unwrap_err();
                assert!(said.contains("그대로 둠"), "{paths:?}: {said}");
            }
        }
        for name in ["한글 a", "b", "dir/x", "dir/deep/y"] {
            assert_eq!(std::fs::read_to_string(d.join(name)).unwrap(), "mine");
        }
        // one that is not there is an error too
        assert!(win::recycle_exact(&[on("none")])[0].is_err());
    }
}
