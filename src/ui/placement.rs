//! Persistence of the host window's position, size, and show state via the Windows registry.

use crate::ui::dpi::window_dpi;
use std::borrow::Cow;
use std::io::ErrorKind;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, SHOW_WINDOW_CMD, SM_CXPADDEDBORDER, SM_CYCAPTION,
    SM_CYSIZEFRAME, SW_HIDE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT,
    WINDOWPLACEMENT_FLAGS, WPF_RESTORETOMAXIMIZED,
};
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

const REG_SUBKEY: &str = "Software\\ExplorerLite";
const REG_VALUE_NAME: &str = "WindowPlacement";

/// Specifies how a new host window should determine its initial placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CascadeMode {
    /// First window: restore saved placement from the registry (or center if none saved).
    None,
    /// Subsequent window: cascade +1 step down-right from the given anchor window's restored
    /// placement (or fall back to the saved placement + 1 step if unavailable).
    FromAnchor(Option<HWND>),
}

/// Restores the window's initial placement while keeping it hidden, and returns
/// `SW_SHOW` or `SW_SHOWMAXIMIZED` for the caller to reveal later.
///
/// # Flow
///
/// ```text
/// restore_window_placement(hwnd, cascade_mode)
/// │
/// ├── CascadeMode::None (first window)
/// │    └── restore_or_center_window(hwnd) -> return saved show_cmd (or SW_SHOW if centered)
/// │
/// └── CascadeMode::FromAnchor(anchor_hwnd) (subsequent window)
///      │  (Note: if a previous anchor closed earlier, `handle_window_exited` already removed it,
///      │   so `anchor_hwnd` is the previous most recently activated surviving window.)
///      │
///      ├── Anchor exists & copy normal placement ok
///      │    └── cascade_window(hwnd) (+1 step from anchor's normal rect) -> return SW_SHOW
///      │
///      └── Fallback (anchor is None on cold-start double launch, or anchor closed mid-startup)
///           └── show_cmd = restore_or_center_window(hwnd)
///                ├── show_cmd != SW_SHOWMAXIMIZED -> cascade_window(hwnd)
///                │     (+1 step from the saved registry position, or from screen center
///                │      if nothing is saved yet — e.g. first run)
///                └── show_cmd == SW_SHOWMAXIMIZED -> skip cascade (will fill screen anyway)
///                -> return show_cmd
/// ```
pub fn restore_window_placement(hwnd: HWND, cascade_mode: CascadeMode) -> SHOW_WINDOW_CMD {
    if let CascadeMode::FromAnchor(anchor_hwnd) = cascade_mode {
        if let Some(anchor_hwnd) = anchor_hwnd
            && try_apply_anchor_normal_placement(hwnd, anchor_hwnd)
        {
            cascade_window(hwnd);
            return SW_SHOW;
        }

        // Fallback
        let show_cmd = restore_or_center_window(hwnd);
        if show_cmd != SW_SHOWMAXIMIZED {
            cascade_window(hwnd);
        }
        return show_cmd;
    }

    // CascadeMode::None
    restore_or_center_window(hwnd)
}

fn restore_or_center_window(hwnd: HWND) -> SHOW_WINDOW_CMD {
    try_restore_window_placement(hwnd)
        // No saved WindowPlacement in registry (first run) / invalid data
        .unwrap_or_else(|| {
            center_window(hwnd);
            SW_SHOW
        })
}

/// Copies `anchor_hwnd`'s normal (restored) position and size onto `hwnd` while keeping `hwnd` hidden.
///
/// # Why `Get/SetWindowPlacement` instead of `GetWindowRect` + `SetWindowPos`?
/// 1. Don't use `GetWindowRect` on the anchor — it gives the wrong rect if the anchor isn't
///    in its normal state (full-screen size when maximized, `-32000, -32000` when minimized).
///    `GetWindowPlacement` always returns the normal restored position and size.
/// 2. No manual taskbar offset math — Windows converts workspace coordinates to screen
///    coordinates for us, even if the taskbar is on the top or left edge.
fn try_apply_anchor_normal_placement(hwnd: HWND, anchor_hwnd: HWND) -> bool {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };

    if let Err(err) = unsafe { GetWindowPlacement(anchor_hwnd, &raw mut wp) } {
        log::warn!("GetWindowPlacement failed for cascade anchor: {err:?}");
        return false;
    }

    wp.length = size_of::<WINDOWPLACEMENT>() as u32;
    // Set this to `SW_HIDE`, otherwise `SetWindowPlacement` uses the anchor's `showCmd`
    // and pops the window up right away before we finish laying it out.
    wp.showCmd = SW_HIDE.0 as u32;
    // Clear any leftover flags (e.g. `WPF_RESTORETOMAXIMIZED`) that might be copied from the anchor.
    wp.flags = WINDOWPLACEMENT_FLAGS::default();
    if let Err(err) = unsafe { SetWindowPlacement(hwnd, &raw const wp) } {
        log::warn!("SetWindowPlacement failed while applying anchor placement: {err:?}");
        return false;
    }

    true
}

/// Reads and applies the saved `WINDOWPLACEMENT` from the registry while keeping `hwnd` hidden.
///
/// # Flow
///
/// ```text
/// │
/// ├── 1. Read registry (HKCU\Software\ExplorerLite\WindowPlacement):
/// │    ├── NotFound     -> return None silently (first run)
/// │    ├── Other error  -> log warning & return None
/// │    └── Ok(val)      -> continue
/// │
/// ├── 2. Validate raw binary payload:
/// │    ├── vtype != REG_BINARY                         -> log warning & return None
/// │    └── bytes.len() != size_of::<WINDOWPLACEMENT>() -> log warning & return None
/// │
/// ├── 3. Deserialize safely & reset `length`:
/// │    ├── read_unaligned -> copy raw bytes safely (registry buffer may not be aligned)
/// │    └── wp.length = size_of::<WINDOWPLACEMENT>() -> overwrite in case saved `length` field is corrupted/wrong
/// │
/// ├── 4. Compute real target `show_cmd` (saved for caller to reveal later):
/// │    ├── SW_SHOWMAXIMIZED -> SW_SHOWMAXIMIZED
/// │    ├── SW_SHOWMINIMIZED && WPF_RESTORETOMAXIMIZED -> SW_SHOWMAXIMIZED
/// │    │   (window was minimized from a maximized state, so restore it maximized)
/// │    └── anything else    -> SW_SHOW
/// │
/// └── 5. Apply placement silently (zero-flicker startup):
///      ├── Override wp.showCmd = SW_HIDE so SetWindowPlacement won't show the window early
///      └── SetWindowPlacement(hwnd, &wp)
///           ├── Err -> log warning & return None
///           └── Ok  -> return Some(show_cmd)
/// ```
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

    // Set this to `SW_HIDE`, otherwise `SetWindowPlacement` uses the anchor's `showCmd`
    // and pops the window up right away before we finish laying it out.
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

/// Shifts `hwnd` diagonally down-right by 1 cascade step relative to its current screen rect.
///
/// If shifting pushes the window past the monitor's work area (`rcWork`), wraps back to the
/// top-left corner of `rcWork` offset by 1 step (clamped to keep the window fully inside `rcWork`).
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Get window's current rect (`GetWindowRect`):
/// │    └── Fail -> warn & return (don't know where the window is).
/// │
/// ├── 2. Find which monitor holds the window (`MonitorFromWindow`):
/// │    └── Falls back to primary monitor via `MONITOR_DEFAULTTOPRIMARY`.
/// │
/// ├── 3. Fill `MONITORINFO` (`GetMonitorInfoW`):
/// │    └── Populates `rcMonitor`, `rcWork`, `dwFlags`. We only use `info.rcWork` (screen minus taskbar).
/// │        Fail -> warn & return (need `info.rcWork` for steps 5-6).
/// │
/// ├── 4. Ask Windows how tall 1 step should be (`step_size`):
/// │    └── `SM_CYCAPTION + SM_CYSIZEFRAME + SM_CXPADDEDBORDER` at `window_dpi(hwnd)`
/// │        (e.g. ~31px at 96 DPI) = title bar + top border height, so the anchor window's
/// │        title bar stays visible. If `<= 0` -> return.
/// │
/// ├── 5. Calculate the max allowed `left` / `top` starting point (`max_x`, `max_y`):
/// │    ├── `max_x = (work.right - width).max(work.left)`  (beyond this -> right edge overflows `rcWork`)
/// │    └── `max_y = (work.bottom - height).max(work.top)`  (beyond this -> bottom edge overflows `rcWork` / taskbar)
/// │        (`.max(work.left/top)` clamps to the origin if the window is wider/taller than `rcWork`.)
/// │        (See `assets/window-cascade/cascade-max-x.png` and `assets/window-cascade/cascade-max-y.png`)
/// │
/// ├── 6. Shift +1 step down-right, OR wrap back to top-left if it hits the edge:
/// │    ├── Normal case (e.g. anchor at `(100, 100)`, `step_size = 31`, `max_x = 920`, `max_y = 440`):
/// │    │   `x = 100 + 31 = 131`, `y = 100 + 31 = 131` (fits -> keep it).
/// │    └── Overflow case (e.g. anchor at `(900, 420)`, `step_size = 31`, `max_x = 920`, `max_y = 440`):
/// │        `x = 931 > 920` or `y = 451 > 440` -> hits the edge!
/// │        Wrap to `(work.left + step_size, work.top + step_size)` (e.g. `(31, 31)`),
/// │        clamped with `.min(max_x)` / `.min(max_y)` so it never overflows `rcWork`.
/// │
/// └── 7. Apply the new `(x, y)` (`SetWindowPos`):
///      ├── `SWP_NOSIZE`     -> keep current width/height (ignore `0, 0`)
///      ├── `SWP_NOZORDER`   -> don't change front/back stacking order
///      └── `SWP_NOACTIVATE` -> don't steal focus or make the hidden window pop up
/// ```
fn cascade_window(hwnd: HWND) {
    let mut rect = RECT::default();
    if let Err(err) = unsafe { GetWindowRect(hwnd, &raw mut rect) } {
        log::warn!("GetWindowRect failed while cascading window: {err:?}");
        return;
    }

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        log::warn!("GetMonitorInfoW failed while cascading window");
        return;
    }

    let dpi = window_dpi(hwnd) as u32;
    let step_size = unsafe {
        GetSystemMetricsForDpi(SM_CYCAPTION, dpi)
            + GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    };
    if step_size <= 0 {
        return;
    }

    let work = info.rcWork;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);

    let mut x = rect.left + step_size;
    let mut y = rect.top + step_size;
    if x > max_x || y > max_y {
        x = (work.left + step_size).min(max_x);
        y = (work.top + step_size).min(max_y);
    }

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
        log::warn!("SetWindowPos failed while cascading window: {err:?}");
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
