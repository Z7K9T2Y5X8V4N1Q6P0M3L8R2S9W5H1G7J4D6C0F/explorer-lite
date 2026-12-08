//! Persistence of the host window's position, size, and show state via the Windows registry.

use std::borrow::Cow;
use std::io::ErrorKind;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, SHOW_WINDOW_CMD, SW_HIDE, SW_SHOW, SW_SHOWMAXIMIZED,
    SW_SHOWMINIMIZED, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPlacement, SetWindowPos,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

const REG_SUBKEY: &str = "Software\\ExplorerLite";
const REG_VALUE_NAME: &str = "WindowPlacement";

/// Restores the saved `WINDOWPLACEMENT` from the registry while keeping the window hidden.
///
/// If no valid placement is saved (e.g. on first run), centers the window on its monitor's
/// work area instead.
///
/// Returns the `SHOW_WINDOW_CMD` so the caller can reveal the window after layout is ready.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Read registry:
/// │    └── Look for HKCU\Software\ExplorerLite\WindowPlacement.
/// │        If missing (first run) or corrupted, center the window on the monitor work area
/// │        and fall back to default normal window (SW_SHOW).
/// │
/// ├── 2. Anti-crash safety checks:
/// │    ├── Size check: Must be EXACTLY 44 bytes (size_of::<WINDOWPLACEMENT>()) to prevent out-of-bounds read crashes.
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
    if let Some(show_cmd) = try_restore_window_placement(hwnd) {
        return show_cmd;
    }

    center_window(hwnd);

    SW_SHOW
}

fn try_restore_window_placement(hwnd: HWND) -> Option<SHOW_WINDOW_CMD> {
    let val = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(REG_SUBKEY)
        .and_then(|key| key.get_raw_value(REG_VALUE_NAME))
    {
        Ok(val) => val,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!("Failed to read HKCU\\{REG_SUBKEY}\\{REG_VALUE_NAME}: {err}");
            return None;
        }
    };
    if val.vtype != RegType::REG_BINARY || val.bytes.len() != size_of::<WINDOWPLACEMENT>() {
        log::warn!(
            "Ignoring invalid HKCU\\{REG_SUBKEY}\\{REG_VALUE_NAME}: type={:?}, len={}",
            val.vtype,
            val.bytes.len(),
        );
        return None;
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
        return None;
    }

    Some(show_cmd)
}

/// Centers `hwnd` within the work area of its current monitor without showing or resizing it.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Get current window dimensions (GetWindowRect):
/// │    └── Calculate width (right - left) and height (bottom - top).
/// │
/// ├── 2. Identify the monitor (MonitorFromWindow):
/// │    └── Query Windows which monitor the window is currently on.
/// │        MONITOR_DEFAULTTOPRIMARY falls back safely to the primary monitor if uninitialized.
/// │
/// ├── 3. Query monitor bounds & strip out the taskbar (GetMonitorInfoW):
/// │    ├── Why rcWork instead of rcMonitor?
/// │    │   rcMonitor represents the raw physical screen including the taskbar; centering against it
/// │    │   causes the window bottom to smash right onto the taskbar.
/// │    │   rcWork (the Work Area) explicitly strips out the taskbar and docked toolbars,
/// │    │   leaving only clean usable space.
/// │    └── Defensive bailout: If Windows fails to query monitor info, return immediately.
/// │
/// └── 4. Centering arithmetic + multi-monitor canvas offset + safety clamping:
///      │
///      ├── [Visual Math Demo: How division by 2 centers the window]
///      │   Suppose screen width = 100, window width = 40:
///      │   ┌─────────────────────────── 100 ───────────────────────────┐ (screen width)
///      │   100 - 40 = 60:
///      │   └──────────────────── 60 ────────────────────┘                (remaining empty space)
///      │   60 / 2 = 30:
///      │   ├─── 30 (padding) ───┤                    ├─── 30 (padding) ───┤
///      │   The remaining 40 fits seamlessly right in the middle:
///      │   ├─── 30 (padding) ───┼── [ 40 Window ] ──┼─── 30 (padding) ───┤
///      │                        ▲
///      │                        └─ Using 30 as local (X, Y) start point achieves perfect centering!
///      │
///      ├── Why MUST we add work.left? (The multi-monitor gotcha!)
///      │   Windows treats all monitors as a single giant virtual canvas using one continuous ruler.
///      │   * Primary monitor: work.left is 0 (adding 0 stays on primary monitor).
///      │   * Secondary monitor (e.g. 1920x1080 to the right): work.left starts at 1920!
///      │     The division by 2 only gives local padding (e.g. 30). If you forget to add work.left,
///      │     the coordinate becomes 30 instead of 1950 (1920 + 30), and the window violently
///      │     teleports from the secondary monitor back to the primary monitor!
///      │
///      └── Why clamp with .max(work.left) / .max(work.top)? (Worst-case airbag)
///          What if the window is LARGER than the screen? (e.g. screen = 100, window = 120):
///          (100 - 120) / 2 = -10 (negative padding!).
///          Without clamping, the window flies into negative coordinates outside the monitor,
///          making the top title bar and close button completely unreachable.
///          .max pins it flush against the top/left edge as a hard stop so users can still grab it.
/// ```
fn center_window(hwnd: HWND) {
    let mut rect = RECT::default();
    if let Err(err) = unsafe { GetWindowRect(hwnd, &raw mut rect) } {
        log::warn!("GetWindowRect failed while centering window: {err:?}");
        return;
    }

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        log::warn!("GetMonitorInfoW failed while centering window");
        return;
    }

    let work = info.rcWork;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let x = (work.left + (work.right - work.left - width) / 2).max(work.left);
    let y = (work.top + (work.bottom - work.top - height) / 2).max(work.top);

    if let Err(err) = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } {
        log::warn!("SetWindowPos failed while centering window: {err:?}");
    }
}

/// Saves the window's current position, size, and maximized state to the registry.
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
