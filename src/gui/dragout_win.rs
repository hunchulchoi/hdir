//! The system's drag and drop of files out of the window (Windows).
//! What is dragged is decided in [`crate::dragout`].

use std::ffi::c_void;
use std::path::PathBuf;

use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, LPARAM, S_OK, WPARAM,
};
use windows::Win32::System::Com::{IBindCtx, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl,
    OleInitialize, OleUninitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, ILFree, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONUP};
use windows_core::{BOOL, HRESULT, HSTRING, implement};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() || keys.0 & MK_RBUTTON.0 != 0 {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// The shell's names of the files; freed when dropped.
struct Names(Vec<*const ITEMIDLIST>);

impl Drop for Names {
    fn drop(&mut self) {
        for &pidl in &self.0 {
            // SAFETY: each came from SHParseDisplayName and is freed once
            unsafe { ILFree(Some(pidl)) };
        }
    }
}

/// The files as the data other programs take, as Explorer would give them.
fn data_of(paths: &[PathBuf]) -> windows_core::Result<IDataObject> {
    let mut names = Names(Vec::with_capacity(paths.len()));
    for path in paths {
        let name = HSTRING::from(crate::platform::shown_path(path).as_os_str());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name, and a place for the answer
        unsafe { SHParseDisplayName(&name, None::<&IBindCtx>, &mut pidl, 0, None)? };
        names.0.push(pidl);
    }
    // SAFETY: the lists live until `names` is dropped, after these calls
    unsafe {
        let items = SHCreateShellItemArrayFromIDLists(&names.0)?;
        items.BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
    }
}

fn handle_of(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// Drag `paths` until the button is let go; returns when that is done. Only
/// a copy is offered: no other program can make the originals go away.
/// Call it on the window's thread.
pub fn drag(window: &Window, paths: &[PathBuf]) -> Result<(), String> {
    let failed =
        |e: windows_core::Error| crate::tr!("끌어내기 실패: {e}", "Cannot drag the files: {e}");
    // SAFETY: balanced below (winit has initialized OLE here already)
    unsafe { OleInitialize(None) }.map_err(failed)?;
    let result = data_of(paths).and_then(|data| {
        let source: IDropSource = Source.into();
        let mut effect = DROPEFFECT_NONE;
        // SAFETY: both objects outlive the call, `effect` is a place for it
        let ended = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        // (dropped and cancelled are successes too)
        ended.ok()
    });
    // SAFETY: the pair of the call above
    unsafe { OleUninitialize() };
    // the release of the button was the drag's: the window still waits for it
    if let Some(hwnd) = handle_of(window) {
        // SAFETY: our own window; a message that is lost changes nothing
        let _ = unsafe { PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0)) };
    }
    result.map_err(failed)
}
