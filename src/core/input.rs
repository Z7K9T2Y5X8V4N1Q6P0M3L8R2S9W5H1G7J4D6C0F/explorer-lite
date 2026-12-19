//! Keyboard input and modifier-key helpers.

use bitflags::bitflags;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

bitflags! {
    /// Bitmask of the standard Windows shortcut modifier keys.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Modifiers: u8 {
        /// `Ctrl` (`VK_CONTROL`) is held down.
        const CTRL = 1 << 0;
        /// `Alt` (`VK_MENU`) is held down.
        const ALT = 1 << 1;
        /// `Shift` (`VK_SHIFT`) is held down.
        const SHIFT = 1 << 2;
        /// Either Windows key (`VK_LWIN` or `VK_RWIN`) is held down.
        const WIN = 1 << 3;
    }
}

impl Modifiers {
    /// Returns the modifier-key state for the current thread message queue.
    #[must_use]
    pub fn current() -> Self {
        // `GetKeyState` returns a signed integer (i16).
        // Windows sets its leftmost bit to `1` when the key is held down, and `0` when released.
        // In signed integers, that leftmost bit is also the sign bit:
        // - `1` -> always negative (`< 0`) -> key is held down
        // - `0` -> always zero or positive (`>= 0`) -> key is released
        // So `< 0` isn't comparing values; it's just a shortcut to check if the key is down.
        let mut mods = Self::empty();
        if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
            mods |= Self::CTRL;
        }
        if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 {
            mods |= Self::ALT;
        }
        if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 {
            mods |= Self::SHIFT;
        }
        if unsafe { GetKeyState(VK_LWIN.0 as i32) < 0 || GetKeyState(VK_RWIN.0 as i32) < 0 } {
            mods |= Self::WIN;
        }
        mods
    }
}
