//! macOS: what winit does not tell of the keyboard and the input method.
//! Elsewhere there is nothing to ask and nothing to do.

#[cfg(target_os = "macos")]
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSTextInputContext};
#[cfg(target_os = "macos")]
use objc2_foundation::MainThreadMarker;

/// The bits of `modifierFlags` that name a side (`IOLLEvent.h`).
#[cfg(target_os = "macos")]
const LEFT_OPTION: usize = 0x20;
#[cfg(target_os = "macos")]
const RIGHT_OPTION: usize = 0x40;

/// Whether Option is down at this moment, whatever window has the focus: its
/// (left, right) side, both `false` where macOS names none.
#[cfg(target_os = "macos")]
pub fn option_down() -> Option<(bool, bool)> {
    // SAFETY: reads a state, no preconditions
    option_of(unsafe { NSEvent::modifierFlags_class() })
}

#[cfg(not(target_os = "macos"))]
pub fn option_down() -> Option<(bool, bool)> {
    None
}

#[cfg(target_os = "macos")]
fn option_of(flags: NSEventModifierFlags) -> Option<(bool, bool)> {
    flags
        .contains(NSEventModifierFlags::NSEventModifierFlagOption)
        .then_some((flags.0 & LEFT_OPTION != 0, flags.0 & RIGHT_OPTION != 0))
}

/// The input method forgets what it has begun to compose. winit forgets its
/// own copy alone when the input method is turned off, and the next letter
/// would go on with the old syllable.
#[cfg(target_os = "macos")]
pub fn forget_composition() {
    if let Some(mtm) = MainThreadMarker::new()
        && let Some(context) = unsafe { NSTextInputContext::currentInputContext(mtm) }
    {
        context.discardMarkedText();
    }
}

#[cfg(not(target_os = "macos"))]
pub fn forget_composition() {}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn option_and_its_side_are_read_from_the_flags() {
        let option = NSEventModifierFlags::NSEventModifierFlagOption.0;
        let shift = NSEventModifierFlags::NSEventModifierFlagShift.0;
        for (flags, down) in [
            (0, None),
            (shift | LEFT_OPTION, None),
            (option, Some((false, false))),
            (option | LEFT_OPTION | shift, Some((true, false))),
            (option | RIGHT_OPTION, Some((false, true))),
            (option | LEFT_OPTION | RIGHT_OPTION, Some((true, true))),
        ] {
            assert_eq!(option_of(NSEventModifierFlags(flags)), down, "{flags:#x}");
        }
    }
}
