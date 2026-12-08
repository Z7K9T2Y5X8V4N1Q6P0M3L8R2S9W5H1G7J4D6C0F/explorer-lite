//! Persistence of the host window's position, size, and show state via the Windows registry.

use std::borrow::Cow;
use std::io::ErrorKind;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, SHOW_WINDOW_CMD, SW_HIDE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SetWindowPlacement, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

const REG_SUBKEY: &str = "Software\\ExplorerLite";
const REG_VALUE_NAME: &str = "WindowPlacement";

/// Restores the saved `WINDOWPLACEMENT` from the registry while keeping the window hidden.
///
/// Returns the `SHOW_WINDOW_CMD` so the caller can reveal the window after layout is ready.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Read registry:
/// │    └── Look for HKCU\Software\ExplorerLite\WindowPlacement.
/// │        If missing (first run) or corrupted, safely fall back to default normal window (SW_SHOW).
/// │
/// ├── 2. Anti-crash safety checks:
/// │    ├── Size check: Must be EXACTLY 44 bytes to prevent out-of-bounds read crashes.
/// │    └── Unaligned read: Copy bytes into a properly aligned struct to prevent CPU crashes.
/// │
/// └── 3. Steal show command & silence the API (Zero-Flicker Launch):
///      ├── Cache whether the window was maximized (SW_SHOWMAXIMIZED vs SW_SHOW).
///      ├── Hijack wp.showCmd = SW_HIDE:
///      │   SetWindowPlacement has an annoying side effect—it immediately shows the window
///      │   using whatever state was saved. Hijacking it to SW_HIDE forces Windows to resize
///      │   silently in the dark, preventing a blank/stuttering window flash before layout finishes.
///      └── Return the cached show command so the caller can reveal it later.
/// ```
pub fn restore_window_placement(hwnd: HWND) -> SHOW_WINDOW_CMD {
    let val = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(REG_SUBKEY)
        .and_then(|key| key.get_raw_value(REG_VALUE_NAME))
    {
        Ok(val) => val,
        Err(err) if err.kind() == ErrorKind::NotFound => return SW_SHOW,
        Err(err) => {
            log::warn!("Failed to read HKCU\\{REG_SUBKEY}\\{REG_VALUE_NAME}: {err}");
            return SW_SHOW;
        }
    };
    if val.vtype != RegType::REG_BINARY || val.bytes.len() != size_of::<WINDOWPLACEMENT>() {
        log::warn!(
            "Ignoring invalid HKCU\\{REG_SUBKEY}\\{REG_VALUE_NAME}: type={:?}, len={}",
            val.vtype,
            val.bytes.len(),
        );
        return SW_SHOW;
    }

    let mut wp = unsafe { std::ptr::read_unaligned(val.bytes.as_ptr().cast::<WINDOWPLACEMENT>()) };
    wp.length = size_of::<WINDOWPLACEMENT>() as u32;

    let show_cmd = if wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || (wp.showCmd == SW_SHOWMINIMIZED.0 as u32 && (wp.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0)
    {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOW
    };

    // Apply the normal rect while keeping the window hidden so the caller can finish
    // laying out child controls before revealing the window with `show_cmd`.
    wp.showCmd = SW_HIDE.0 as u32;
    if let Err(err) = unsafe { SetWindowPlacement(hwnd, &raw const wp) } {
        log::warn!("SetWindowPlacement failed: {err:?}");
        return SW_SHOW;
    }

    show_cmd
}

/// Saves the window's current position, size, and maximized state to the registry.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Get window info:
/// │    └── Ask Windows for current placement (coordinates, size, maximized state).
/// │
/// ├── 2. Open or create registry key:
/// │    └── create_subkey opens the key if it exists, or automatically creates it on the first exit.
/// │
/// └── 3. Save to registry:
///      └── Write the struct as raw binary data to WindowPlacement.
/// ```
pub fn save_window_placement(hwnd: HWND) {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };

    if let Err(err) = unsafe { GetWindowPlacement(hwnd, &raw mut wp) } {
        log::warn!("GetWindowPlacement failed: {err:?}");
        return;
    }

    let bytes = unsafe {
        std::slice::from_raw_parts((&raw const wp).cast::<u8>(), size_of::<WINDOWPLACEMENT>())
    };
    let value = RegValue {
        bytes: Cow::Borrowed(bytes),
        vtype: RegType::REG_BINARY,
    };

    if let Err(err) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(REG_SUBKEY)
        .and_then(|(key, _)| key.set_raw_value(REG_VALUE_NAME, &value))
    {
        log::warn!("Failed to save HKCU\\{REG_SUBKEY}\\{REG_VALUE_NAME}: {err}");
    }
}
