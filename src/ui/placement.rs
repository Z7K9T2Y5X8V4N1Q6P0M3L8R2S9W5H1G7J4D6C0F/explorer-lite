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
    WPF_RESTORETOMAXIMIZED,
};
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

const REG_SUBKEY: &str = "Software\\ExplorerLite";
const REG_VALUE_NAME: &str = "WindowPlacement";

/// Restores the saved `WINDOWPLACEMENT` from the registry while keeping the window hidden.
///
/// If no valid placement is saved (e.g. on first run), centers the window on its monitor's
/// work area (`rcWork`, excluding the taskbar) instead.
///
/// When `cascade_step` is `Some(step)` and the restored window is not maximized, shifts the
/// window diagonally so new windows don't stack right on top of existing ones.
///
/// Returns `SW_SHOW` or `SW_SHOWMAXIMIZED` for later—keeps the window hidden until the caller
/// finishes putting the address bar and file list inside.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Try loading saved position & size (`try_restore_window_placement`):
/// │    ├── Found -> keep the saved `show_cmd`
/// │    └── None  -> center on monitor's `rcWork` (screen minus taskbar) and fall back to `SW_SHOW`
/// │
/// ├── 2. Cascade if another window is already open (`Some(step)`):
/// │    └── If not maximized -> shift diagonally down-right so it doesn't stack on top of existing ones
/// │
/// └── 3. Return `show_cmd` (caller shows the window once child controls are laid out)
/// ```
pub fn restore_window_placement(hwnd: HWND, cascade_step: Option<u32>) -> SHOW_WINDOW_CMD {
    let show_cmd = if let Some(show_cmd) = try_restore_window_placement(hwnd) {
        show_cmd
    } else {
        center_window(hwnd);

        SW_SHOW
    };

    if show_cmd != SW_SHOWMAXIMIZED
        && let Some(step) = cascade_step
    {
        cascade_window(hwnd, step);
    }

    show_cmd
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

/// Offsets a reused window diagonally inside its monitor's work area (`rcWork`)
/// so it doesn't sit directly on top of an already open window.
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
/// │        Fail -> warn & return (need `info.rcWork` for steps 5-7).
/// │
/// ├── 4. Ask Windows how tall 1 step should be (`step_size`):
/// │    └── `SM_CYCAPTION + SM_CYSIZEFRAME + SM_CXPADDEDBORDER` at `window_dpi(hwnd)`
/// │        = actual title bar + top border height, so the previous window's title bar stays visible.
/// │        If `<= 0` -> return (avoids divide-by-zero in step 6).
/// │
/// ├── 5. Calculate the max allowed `left` / `top` starting point (`max_x`, `max_y`):
/// │    ├── `max_x = (work.right - width).max(work.left)`  (beyond this -> right edge overflows `rcWork`)
/// │    └── `max_y = (work.bottom - height).max(work.top)`  (beyond this -> bottom edge overflows `rcWork` / taskbar)
/// │        (`.max(work.left/top)` clamps to the origin if window is wider/taller than `rcWork`.)
/// │
/// ├── 6. How many windows can fit? (`max_slots` & `offset`):
/// │    │  Formula:  total distance we can move  ÷  distance per step
/// │    │            =  max windows that fit on this screen (`rcWork`) (without going off-screen)
/// │    │  (See `assets/window-cascade/cascade-max-x.png` and `assets/window-cascade/cascade-max-y.png`)
/// │    │
/// │    ├── `max_slots = ((max_x - work.left) / step_size).min((max_y - work.top) / step_size)`
/// │    │   Shortest-side rule: diagonal shifting moves right AND down by `step_size` together.
/// │    │   If 29 fit horizontally and only 14 fit vertically, take 14 — otherwise the 15th
/// │    │   window hits the bottom edge even though the right side still has room.
/// │    │   If `<= 0` -> no room to shift at all, return.
/// │    │
/// │    ├── `slot = (step % max_slots) + 1` and `offset = slot * step_size`:
/// │    │   Example (`max_slots = 14`, `step_size = 31px`):
/// │    │   ├── step =  0 -> (0  % 14) + 1 =  1 -> offset =  1 * 31 =  31px  (1st duplicate window already shifts!)
/// │    │   ├── step =  1 -> (1  % 14) + 1 =  2 -> offset =  2 * 31 =  62px
/// │    │   ├── ...
/// │    │   ├── step = 13 -> (13 % 14) + 1 = 14 -> offset = 14 * 31 = 434px  (last slot before bottom wall)
/// │    │   └── step = 14 -> (14 % 14) + 1 =  1 -> offset =  1 * 31 =  31px  (wraps back to slot 1!)
/// │    │
/// │    │   (`+ 1`: `step = 0` is already the 1st duplicate window, so it must shift 1 step, not 0px.)
/// │    │   (`% max_slots`: loops back to slot 1 once all slots are used.)
/// │
/// ├── 7. Move from current spot, OR jump back to top-left if it hits the edge:
/// │    ├── Try shifting from the previous window: `x = rect.left + offset`, `y = rect.top + offset`.
/// │    └── If `x > max_x || y > max_y` (hit the right or bottom wall):
/// │        Jump back to `rcWork` top-left + `offset`: `(work.left + offset, work.top + offset)`,
/// │        clamped with `.min(max_x)` / `.min(max_y)` as a final safety stop.
/// │
/// │        Example (`work = (0, 0)`, `max_x = 920`, `max_y = 440`, `offset = 93px`):
/// │        ├── Previous window at `(800, 400)` -> try `(893, 493)`
/// │        ├── `493 > 440` -> hits the bottom wall!
/// │        └── Jump back to `(0 + 93, 0 + 93)` = `(93, 93)`
/// │            (if even `work.top + offset > max_y`, `.min(max_y)` pins it at `max_y` so it never overflows).
/// │
/// └── 8. Apply the new `(x, y)` (`SetWindowPos`):
///      ├── `SWP_NOSIZE`     -> keep current width/height (ignore `0, 0`)
///      ├── `SWP_NOZORDER`   -> don't change front/back stacking order
///      └── `SWP_NOACTIVATE` -> don't steal focus or make the hidden window pop up
/// ```
fn cascade_window(hwnd: HWND, step: u32) {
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

    let max_slots = ((max_x - work.left) / step_size).min((max_y - work.top) / step_size);
    if max_slots <= 0 {
        return;
    }

    let slot = (step % max_slots as u32) as i32 + 1;
    let offset = slot * step_size;

    let mut x = rect.left + offset;
    let mut y = rect.top + offset;
    if x > max_x || y > max_y {
        x = (work.left + offset).min(max_x);
        y = (work.top + offset).min(max_y);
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
