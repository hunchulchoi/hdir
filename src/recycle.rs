//! Deleting to the Recycle Bin of Windows, and never past it.
//!
//! Where a place has no bin (a network share, a `subst` drive), the Shell
//! deletes for good, says nothing and reports success, also with
//! `FOF_WANTNUKEWARNING` (measured on Windows 11; the `trash` crate passes
//! just that). But it tells a progress sink before each item whether that can
//! go to the bin, and stops when the sink says no.
//!
//! Not known this way: an item larger than the bin takes. The Shell says of
//! one, too, that it can go there. So it is measured before, against the
//! limit that Windows keeps for the user and the volume.
#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::RefCell;
use std::collections::HashMap;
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
            Fate::Refused => t(
                "휴지통으로 보내지 못해 그대로 둠. 이 디스크에는 휴지통이 없을 수 있음",
                "Not moved to the trash, and left as it was. This disk may have no trash",
            ),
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
/// How Windows counts is not known. This is the size that a program reads: a
/// sparse or compressed file that would go in may be refused.
fn size_until(path: &Path, enough: u64) -> Result<u64, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Ok(if meta.is_file() { meta.len() } else { 0 });
    }
    let (mut size, mut left) = (0u64, vec![path.to_path_buf()]);
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            // (Windows gives this with the list: no call for each file)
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
    /// The least that Windows gives a bin by itself, of `total` bytes.
    fn guess(volume: String, total: u64) -> Limit {
        Limit {
            volume,
            bytes: total / 20,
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

/// Give `shell` those of `paths` that are fit for it, by their `exact` names
/// and with the `limit` of the bin there. An answer for each.
fn what_fits(
    paths: &[PathBuf],
    load: &mut Load,
    exact: impl Fn(&Path) -> Result<PathBuf, String>,
    limit: impl Fn(&Path) -> Result<Limit, String>,
    shell: impl FnOnce(&[PathBuf]) -> Vec<Result<(), String>>,
) -> Vec<(PathBuf, Result<(), String>)> {
    let checked = paths.iter().map(|path| {
        let path = exact(path)?;
        load.add(&path, limit(&path)?)?;
        Ok(path)
    });
    let checked: Vec<Result<PathBuf, String>> = checked.collect();
    let good: Vec<PathBuf> = checked.iter().flatten().cloned().collect();
    let mut done = shell(&good).into_iter();
    let answers = checked
        .into_iter()
        .map(|path| path.and_then(|_| done.next().expect("one for each")));
    paths.iter().cloned().zip(answers).collect()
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

    use super::{Fate, Limit, Load, Watch, all, for_the_shell, no_device, what_fits};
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
        what_fits(paths, load, exact, limit, recycle_exact)
    }

    /// How many bytes the bin for `path` takes. Windows notes it for the user
    /// when it makes the bin: before that it is guessed.
    pub fn limit(path: &Path) -> std::result::Result<Limit, String> {
        let root = path.parent().and_then(root);
        let space = root.as_deref().and_then(space);
        let name = root.as_deref().and_then(volume);
        if let Some(name) = &name
            && let Some(bytes) = noted(name)
        {
            return Ok(Limit {
                volume: name.clone(),
                bytes,
                guessed: false,
            });
        }
        match (root, space) {
            (Some(root), Some((_, total))) => {
                let name = name.unwrap_or_else(|| String::from_utf16_lossy(&root));
                Ok(Limit::guess(name, total))
            }
            _ => Err(t(
                "휴지통의 한도를 알 수 없어 그대로 둠",
                "Left as it was: how much the trash takes is not known",
            )
            .into()),
        }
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

    /// Free and all bytes of the volume at `root`.
    pub(super) fn space(root: &[u16]) -> Option<(u64, u64)> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        debug_assert_eq!(root.last(), Some(&0));
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: `root` ends in a NUL, and both numbers are written before
        // the call is over.
        let found = unsafe {
            GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
        };
        (found != 0 && total > 0).then_some((free, total))
    }

    /// Where `path` is. The folder is followed, the item itself is not: it
    /// may be a link.
    fn exact(path: &Path) -> std::result::Result<PathBuf, String> {
        // (first: `absolute` may make another path of such a name)
        no_device(path)?;
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(t("드라이브 전체임", "a whole drive").into());
        };
        let path = folder.canonicalize().map_err(|e| e.to_string())?.join(name);
        // (the Shell would take the look-alike)
        crate::platform::plain_only(&path)?;
        if path.to_str().is_none() {
            // (and with one in the bin that cannot be listed any more)
            return Err(t(
                "이름이 올바른 유니코드가 아니어서 휴지통에 넣지 않음",
                "Not moved to the trash: the name is no valid Unicode",
            )
            .into());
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
        assert_eq!((limit.bytes, limit.guessed), (5 << 30, true));
        assert!(limit.text().contains("5.0 GB로 추정"));
        assert_eq!(takes(3 << 29).text(), "한도 1.5 GB");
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
            true => Ok(Limit::guess("w".into(), 2000)),
            false => Ok(takes(100)),
        };
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, ["a", "c", "d"].map(on));
            vec![Ok(()); 3]
        };
        let mut load = Load::default();
        let done = what_fits(&paths, &mut load, |path| Ok(path.into()), limit, shell);
        let ok: Vec<bool> = done.iter().map(|(_, result)| result.is_ok()).collect();
        // (with `e` it would be just the limit)
        assert_eq!(ok, [true, false, true, true, false]);
        assert!(done[1].1.as_ref().unwrap_err().contains("함께 지우는"));
        // and with what went in the call before
        let shell = |got: &[PathBuf]| vec![Ok(()); got.len()];
        let one = &paths[4..];
        let done = what_fits(one, &mut load, |path| Ok(path.into()), limit, shell);
        assert!(done[0].1.is_err());
        let done = what_fits(
            one,
            &mut Load::default(),
            |path| Ok(path.into()),
            limit,
            shell,
        );
        assert_eq!(done[0].1, Ok(()));
        // no limit at all: nothing goes
        let none = |_: &Path| Err("not known".to_string());
        let done = what_fits(
            &paths,
            &mut Load::default(),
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
            true => Err("odd".to_string()),
            false => Ok(path.to_path_buf()),
        };
        let shell = |got: &[PathBuf]| {
            assert_eq!(got, ["a", "b", "used"].map(on));
            vec![Ok(()), Ok(()), Err("in use".into())]
        };
        let done = what_fits(
            &paths,
            &mut Load::default(),
            exact,
            |_| Ok(takes(100)),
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
        let (free, total) = win::space(&win::root(&exact).unwrap()).unwrap();
        assert!(0 < free && free < total);
        let limit = win::limit(&exact.join("a")).unwrap();
        assert_eq!(limit.volume, plain);
        assert!(0 < limit.bytes && limit.bytes <= total, "{limit:?}");
        // there is no such place
        assert!(win::limit(Path::new(r"\\?\UNC\no.invalid\x\a")).is_err());
    }

    /// Not a test: what does Windows do with a file larger than the bin?
    /// It may empty the bin for it. So it runs only when asked for by name
    /// and with `HDIR_MEASURE_BIN=1`, and only with an empty bin.
    ///
    /// `cargo test --lib measure_a_file_larger_than_the_bin -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore = "may empty the real Recycle Bin"]
    fn measure_a_file_larger_than_the_bin() {
        if std::env::var_os("HDIR_MEASURE_BIN").is_none_or(|v| v != "1") {
            println!("not run: HDIR_MEASURE_BIN is not 1");
            return;
        }
        let store = crate::trash::system_store();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let limit = win::limit(&dir.join("a")).unwrap();
        assert!(!limit.guessed, "the limit is not known: {limit:?}");
        println!("{limit:?}");
        let size = limit.bytes + (1 << 20);
        for sparse in [true, false] {
            let held = store.list().unwrap();
            assert!(held.is_empty(), "the bin holds {} items", held.len());
            let (free, _) = win::space(&win::root(&dir).unwrap()).unwrap();
            if !sparse && free < size.saturating_mul(2) {
                println!("not sparse: not run, only {free} bytes are free");
                continue;
            }
            let file = dir.join(format!("hdir-measure-{}-{sparse}", std::process::id()));
            std::fs::write(&file, "").unwrap();
            if sparse {
                let made = std::process::Command::new("fsutil")
                    .args(["sparse", "setflag"])
                    .arg(for_the_shell(&file.to_string_lossy()))
                    .output()
                    .unwrap();
                assert!(made.status.success(), "{made:?}");
            }
            let open = std::fs::File::options().write(true).open(&file).unwrap();
            open.set_len(size).unwrap();
            drop(open);
            let said = win::recycle_exact(std::slice::from_ref(&file));
            let now = store.list().unwrap();
            println!("sparse {sparse}, {size} bytes: {said:?}");
            println!("  still there: {}", file.symlink_metadata().is_ok());
            println!("  in the bin: {}", now.len());
            // (it was empty: this is the file)
            let ours = |e: &&crate::trash::TrashEntry| {
                e.original_path()
                    .is_some_and(|p| p.file_name() == file.file_name())
            };
            let ours: Vec<_> = now.iter().filter(ours).cloned().collect();
            store.purge(&ours).unwrap();
        }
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
