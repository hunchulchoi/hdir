//! macOS: the application menu's Quit (Cmd+Q) is a normal quit.
//!
//! winit makes that item call `terminate:`, which ends the process with no
//! question. It gets a target of ours that only notes the request; the loop
//! then does what it does for the close button. (`performClose:` would not
//! do: AppKit disables it while the window is minimized.) Quit in the Dock and
//! log-out do not use the menu; see [`super::ending`].

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, DeclaredClass, declare_class, msg_send_id, mutability, sel};
use objc2_app_kit::{NSApplication, NSMenuItem};
use objc2_foundation::MainThreadMarker;

declare_class!(
    struct QuitTarget;

    // SAFETY: NSObject has no rules for subclasses, and there is no Drop
    unsafe impl ClassType for QuitTarget {
        type Super = NSObject;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "HdirQuitTarget";
    }

    impl DeclaredClass for QuitTarget {
        type Ivars = Cell<bool>;
    }

    unsafe impl QuitTarget {
        #[method(hdirQuit:)]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.ivars().set(true);
        }
    }
);

/// The menu item's target and the items that point at it: an item does not
/// keep its target alive.
pub struct MenuQuit {
    target: Retained<QuitTarget>,
    items: Vec<Retained<NSMenuItem>>,
}

impl MenuQuit {
    /// Point Quit at a new target. `None` off the main thread or when the
    /// menu has no such item: it then stays as it was.
    pub fn install() -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let menubar = unsafe { NSApplication::sharedApplication(mtm).mainMenu() }?;
        let this = mtm.alloc::<QuitTarget>().set_ivars(Cell::new(false));
        // SAFETY: `init` of an NSObject subclass whose ivars are set
        let target: Retained<QuitTarget> = unsafe { msg_send_id![super(this), init] };
        let mut items = Vec::new();
        for top in unsafe { menubar.itemArray() }.iter() {
            let Some(menu) = (unsafe { top.submenu() }) else {
                continue;
            };
            for item in unsafe { menu.itemArray() }.iter_retained() {
                if unsafe { item.action() } == Some(sel!(terminate:)) {
                    // SAFETY: the target has this method, with the one
                    // argument (the sender) a menu action takes
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setAction(Some(sel!(hdirQuit:)));
                    }
                    items.push(item);
                }
            }
        }
        (!items.is_empty()).then_some(Self { target, items })
    }

    /// True once for each time Quit was chosen.
    pub fn take(&self) -> bool {
        self.target.ivars().replace(false)
    }
}

impl Drop for MenuQuit {
    fn drop(&mut self) {
        for item in &self.items {
            // SAFETY: no target is always a valid one
            unsafe { item.setTarget(None) };
        }
    }
}
