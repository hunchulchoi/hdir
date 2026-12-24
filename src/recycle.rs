//! Deleting to the Recycle Bin of Windows, and never past it.
//!
//! Where a place has no bin (a network share, a `subst` drive), the Shell
//! deletes for good, says nothing and reports success, also with
//! `FOF_WANTNUKEWARNING` (measured on Windows 11; the `trash` crate passes
//! just that). But it tells a progress sink before each item whether that can
//! go to the bin, and stops when the sink says no.
//!
//! Not known this way: an item larger than the bin takes. The Shell says of
//! one, too, that it can go there.

use crate::i18n::t;

/// What the Shell told while it deleted.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Seen {
    /// The Shell would have deleted something for good: it was stopped.
    refused: bool,
    /// Items that are in the bin now.
    recycled: usize,
    /// The first one that failed.
    failed: Option<String>,
}

/// Is the Shell going to move the item to the bin? (`dwFlags` of
/// `PreDeleteItem`; `TSF_DELETE_RECYCLE_IF_POSSIBLE`.)
#[cfg_attr(not(windows), allow(dead_code))]
fn goes_to_the_bin(flags: u32) -> bool {
    flags & 0x80 != 0
}

/// Did all `items` go to the bin? `ended`: what the whole call said.
#[cfg_attr(not(windows), allow(dead_code))]
fn verdict(
    seen: &Seen,
    items: usize,
    ended: Result<(), String>,
    aborted: bool,
) -> Result<(), String> {
    if seen.refused {
        let e = t(
            "Windows가 휴지통을 쓰지 않는 위치",
            "Windows does not recycle there",
        );
        return Err(crate::tr!(
            "휴지통으로 보내지 못해 그대로 둠. 이 디스크에는 휴지통이 없을 수 있음: {e}",
            "Not moved to the trash, and left as it was. This disk may have no trash: {e}"
        ));
    }
    if let Some(why) = &seen.failed {
        return Err(why.clone());
    }
    ended?;
    if aborted {
        return Err(t("지우는 일이 중단됨", "the delete was aborted").into());
    }
    if seen.recycled < items {
        return Err(t(
            "휴지통에서 확인되지 않음: 아주 지워졌을 수 있음",
            "not seen in the trash: it may be deleted for good",
        )
        .into());
    }
    Ok(())
}

/// `path` as the Shell reads it: `canonicalize` gives `\\?\C:\x` and
/// `\\?\UNC\server\share`, which it does not take.
#[cfg_attr(not(windows), allow(dead_code))]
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
pub use win::recycle;

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use windows::Win32::Foundation::E_ABORT;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_UI, FOF_WANTNUKEWARNING, FileOperation, IFileOperation,
        IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
        SHCreateItemFromParsingName,
    };
    use windows_core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

    use super::{Seen, for_the_shell, goes_to_the_bin, verdict};

    /// COM on this thread, as the `trash` crate wants it too.
    struct Com(bool);

    impl Com {
        fn start() -> Com {
            // SAFETY: no pointers; undone in `drop` when it was done here.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            // (an error: it was started in the other way, which does as well)
            Com(hr.is_ok())
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: goes with the call in `start`, on the same thread.
                unsafe { CoUninitialize() }
            }
        }
    }

    #[implement(IFileOperationProgressSink)]
    struct Sink(Rc<RefCell<Seen>>);

    impl IFileOperationProgressSink_Impl for Sink_Impl {
        fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Result<()> {
            // (a folder is asked about before what is in it)
            if goes_to_the_bin(flags) {
                return Ok(());
            }
            self.0.borrow_mut().refused = true;
            Err(E_ABORT.into())
        }
        fn PostDeleteItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            ended: HRESULT,
            in_the_bin: Ref<IShellItem>,
        ) -> Result<()> {
            let mut seen = self.0.borrow_mut();
            if ended.is_err() {
                let why = windows_core::Error::from(ended).to_string();
                seen.failed.get_or_insert(why);
            } else if !in_the_bin.is_null() {
                seen.recycled += 1;
            }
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

    /// Move all of `paths` to the Recycle Bin. Where that cannot be, nothing
    /// is deleted; `Err` when not every one went there. Blocking.
    pub fn recycle(paths: &[PathBuf]) -> std::result::Result<(), String> {
        let exact: std::result::Result<Vec<PathBuf>, String> = paths
            .iter()
            .map(|path| {
                let path = std::path::absolute(path).map_err(|e| e.to_string())?;
                // (the folder is followed, the item itself is not: it may be
                // a link)
                let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                    return Err(crate::i18n::t("드라이브 전체임", "a whole drive").to_string());
                };
                let folder = folder.canonicalize().map_err(|e| e.to_string())?;
                Ok(folder.join(name))
            })
            .collect();
        recycle_exact(&exact?)
    }

    /// The same for paths that are taken as they are.
    pub(super) fn recycle_exact(paths: &[PathBuf]) -> std::result::Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        // (first, so that it ends last)
        let _com = Com::start();
        let seen = Rc::new(RefCell::new(Seen::default()));
        let (ended, aborted) = run(paths, &seen).map_err(|e| e.to_string())?;
        let seen = seen.borrow();
        verdict(
            &seen,
            paths.len(),
            ended.map_err(|e| e.to_string()),
            aborted,
        )
    }

    fn item(path: &Path) -> Result<IShellItem> {
        // (the Shell takes no name that is no Unicode)
        let name = path
            .to_str()
            .ok_or_else(|| windows_core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
        let name = HSTRING::from(for_the_shell(name));
        // SAFETY: `name` ends in a NUL and lives until the call is over.
        unsafe { SHCreateItemFromParsingName(&name, None) }
    }

    /// `Err`: nothing was started.
    fn run(paths: &[PathBuf], seen: &Rc<RefCell<Seen>>) -> Result<(Result<()>, bool)> {
        // SAFETY: COM runs on this thread (`Com`), and all that is made here
        // is let go before that ends.
        unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING)?;
            let sink: IFileOperationProgressSink = Sink(Rc::clone(seen)).into();
            // (without the sink nothing would hold the Shell back)
            let cookie = op.Advise(&sink)?;
            for path in paths {
                op.DeleteItem(&item(path)?, None)?;
            }
            let ended = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map_or(true, |b| b.as_bool());
            let _ = op.Unadvise(cookie);
            Ok((ended, aborted))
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
    fn all_items_have_to_be_in_the_bin() {
        let two = Seen {
            recycled: 2,
            ..Seen::default()
        };
        assert_eq!(verdict(&two, 2, Ok(()), false), Ok(()));
        // the Shell says that all went well, and one is not there
        let said = verdict(&two, 3, Ok(()), false).unwrap_err();
        assert!(said.contains("아주 지워졌을 수"), "{said}");
        assert!(verdict(&two, 2, Ok(()), true).is_err());
        assert_eq!(verdict(&two, 2, Err("x".into()), false), Err("x".into()));
        let failed = Seen {
            failed: Some("in use".into()),
            ..two.clone()
        };
        assert_eq!(verdict(&failed, 2, Ok(()), false), Err("in use".into()));
        // (the refusal is told, not the abort that comes of it)
        let refused = Seen {
            refused: true,
            ..failed
        };
        let said = verdict(&refused, 2, Err("aborted".into()), true).unwrap_err();
        assert!(said.contains("그대로 둠"), "{said}");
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
            let said = win::recycle_exact(&paths).unwrap_err();
            assert!(said.contains("그대로 둠"), "{paths:?}: {said}");
        }
        for name in ["한글 a", "b", "dir/x", "dir/deep/y"] {
            assert_eq!(std::fs::read_to_string(d.join(name)).unwrap(), "mine");
        }
        // one that is not there is an error too
        assert!(win::recycle_exact(&[on("none")]).is_err());
    }
}
