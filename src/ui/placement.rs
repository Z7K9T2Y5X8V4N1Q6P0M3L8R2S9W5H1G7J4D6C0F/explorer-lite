//! Persistence and coordinator-side planning of host window position, size, and show state.

use crate::ui::dpi::{BASE_DPI, monitor_dpi, system_dpi};
use crate::ui::window::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH};
use std::borrow::Cow;
use std::io::ErrorKind;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromRect,
};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, SHOW_WINDOW_CMD, SM_CXPADDEDBORDER, SM_CYCAPTION, SM_CYSIZEFRAME, SW_SHOW,
    SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

const REG_SUBKEY: &str = "Software\\ExplorerLite";
const REG_VALUE_NAME: &str = "WindowPlacement";

/// Precomputed initial placement (in screen coordinates) assigned synchronously by the
/// IPC coordinator before spawning a window thread.
///
/// Computing the target rect on the coordinator thread guarantees that rapid consecutive
/// launches strictly cascade step-by-step instead of waiting for the previous window to
/// finish `ShowWindow` and asynchronously report its `HWND`.
#[derive(Clone, Copy, Debug)]
pub struct InitialPlacement {
    /// Target normal (restored) window rectangle in screen coordinates.
    pub rect: RECT,
    /// Initial show command (`SW_SHOW` or `SW_SHOWMAXIMIZED`) passed to `ShowWindow`.
    pub show_cmd: SHOW_WINDOW_CMD,
}

/// Computes the initial placement for the first window (saved registry placement, or centered
/// default bounds on first run).
pub fn plan_first_window_placement() -> InitialPlacement {
    load_saved_placement()
        // Fallback to a centered default window when no valid saved placement is available
        // (e.g. first run / missing entry, registry read error, or corrupted/invalid data).
        .unwrap_or_else(|| InitialPlacement {
            rect: centered_default_rect(),
            show_cmd: SW_SHOW,
        })
}

/// Computes the next cascaded placement by stepping +1 down-right from `base_rect`
/// (in screen coordinates), wrapping back to the top-left of the work area on overflow.
pub fn plan_cascaded_placement_from_rect(base_rect: RECT) -> InitialPlacement {
    InitialPlacement {
        rect: cascade_rect(base_rect),
        show_cmd: SW_SHOW,
    }
}

/// Computes the next cascaded placement from a live anchor window's normal (restored) rect,
/// falling back to the saved registry placement (or centered default) if the anchor cannot
/// be queried.
///
/// # Flow
///
/// ```text
/// plan_cascaded_placement_from_anchor(anchor_hwnd)
/// │  (Note: if a previous anchor closed earlier, `handle_window_exited` already removed it,
/// │   so `anchor_hwnd` is the previous most recently activated surviving window.)
/// │
/// ├── Anchor exists & `read_anchor_normal_rect(anchor_hwnd)` returns `Some(anchor_rect)`
/// │    └── `plan_cascaded_placement_from_rect(anchor_rect)`
/// │          (+1 step from anchor's normal rect) -> return `InitialPlacement { rect, SW_SHOW }`
/// │
/// └── Fallback (anchor is None, or anchor closed / `GetWindowPlacement` failed)
///      └── `fallback = plan_first_window_placement()`
///           ├── `fallback.show_cmd == SW_SHOWMAXIMIZED` -> skip cascade (will fill screen anyway)
///           │     -> return `fallback`
///           └── `fallback.show_cmd != SW_SHOWMAXIMIZED` -> `plan_cascaded_placement_from_rect(fallback.rect)`
///                 (+1 step from saved registry position, or from screen center
///                  if nothing is saved yet — e.g. first run)
///                 -> return `InitialPlacement { rect, SW_SHOW }`
/// ```
pub fn plan_cascaded_placement_from_anchor(anchor_hwnd: Option<HWND>) -> InitialPlacement {
    if let Some(anchor_hwnd) = anchor_hwnd
        && let Some(anchor_rect) = read_anchor_normal_rect(anchor_hwnd)
    {
        return plan_cascaded_placement_from_rect(anchor_rect);
    }

    let fallback = plan_first_window_placement();
    if fallback.show_cmd == SW_SHOWMAXIMIZED {
        fallback
    } else {
        plan_cascaded_placement_from_rect(fallback.rect)
    }
}

/// Applies a precomputed [`InitialPlacement`] to a hidden window without showing or activating it,
/// and returns the `SHOW_WINDOW_CMD` for the caller to reveal later.
pub fn apply_window_placement(hwnd: HWND, placement: InitialPlacement) -> SHOW_WINDOW_CMD {
    let rect = placement.rect;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;

    if let Err(err) = unsafe {
        SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } {
        log::warn!("SetWindowPos failed while applying initial placement: {err:?}");
    }

    placement.show_cmd
}

/// Reads `anchor_hwnd`'s normal (restored) rect in screen coordinates via `GetWindowPlacement`.
///
/// # Why `GetWindowPlacement` instead of `GetWindowRect`?
/// `GetWindowRect` gives the wrong rect if the anchor isn't in its normal state
/// (full-screen size when maximized, `-32000, -32000` when minimized).
/// `GetWindowPlacement` always returns the normal restored position and size in workspace
/// coordinates, which we then convert to screen coordinates via [`workspace_rect_to_screen_rect`].
fn read_anchor_normal_rect(anchor_hwnd: HWND) -> Option<RECT> {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };

    if let Err(err) = unsafe { GetWindowPlacement(anchor_hwnd, &raw mut wp) } {
        log::warn!("GetWindowPlacement failed for cascade anchor: {err:?}");
        return None;
    }

    Some(workspace_rect_to_screen_rect(wp.rcNormalPosition))
}

/// Reads the saved `WINDOWPLACEMENT` from the registry and converts it to screen coordinates.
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
/// ├── 3. Deserialize safely:
/// │    └── read_unaligned -> copy raw bytes safely (registry buffer may not be aligned)
/// │
/// ├── 4. Compute real target `show_cmd` (saved for caller to reveal later):
/// │    ├── SW_SHOWMAXIMIZED -> SW_SHOWMAXIMIZED
/// │    ├── SW_SHOWMINIMIZED && WPF_RESTORETOMAXIMIZED -> SW_SHOWMAXIMIZED
/// │    │   (window was minimized from a maximized state, so restore it maximized)
/// │    └── anything else    -> SW_SHOW
/// │
/// └── 5. Convert workspace rect to screen coordinates & clamp into an online monitor:
///      ├── `workspace_rect_to_screen_rect(wp.rcNormalPosition)`
///      └── `clamp_rect_to_work_area(...)` (falls back to the primary monitor if a previously
///          used secondary monitor was disconnected)
///          -> return Some(InitialPlacement { rect, show_cmd })
/// ```
fn load_saved_placement() -> Option<InitialPlacement> {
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

    let wp = unsafe { std::ptr::read_unaligned(val.bytes.as_ptr().cast::<WINDOWPLACEMENT>()) };
    let show_cmd = if wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || (wp.showCmd == SW_SHOWMINIMIZED.0 as u32 && (wp.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0)
    {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOW
    };

    Some(InitialPlacement {
        rect: clamp_rect_to_work_area(workspace_rect_to_screen_rect(wp.rcNormalPosition)),
        show_cmd,
    })
}

/// Clamps a screen-coordinate rectangle into an online monitor's work area (`rcWork`).
///
/// # Why this is needed (and why the other helpers don't cover it)
///
/// ```text
/// Suppose you dragged the window onto a secondary monitor (`left = 2200`), closed the app,
/// then unplugged that monitor and reopened on primary (`0..1920`):
/// ├── `workspace_rect_to_screen_rect()`: calls `MonitorFromRect(..., MONITOR_DEFAULTTOPRIMARY)`,
/// │     which only PICKS the primary monitor to add the taskbar origin offset (`offset_x` /
/// │     `offset_y`) — it does not clamp, so `2200` is returned still off-screen.
/// ├── `cascade_rect()`: DOES rescue off-screen rects (via `max_x`/`max_y` wrap to `(0, 0)`),
/// │     but the FIRST window (and the `SW_SHOWMAXIMIZED` fallback) skips `cascade_rect()`!
/// └── `apply_window_placement()`: uses `SetWindowPos` (literal), NOT `SetWindowPlacement`
///       (smart). Passing `2200` to `SetWindowPos` opens the window invisibly off-screen.
/// So `load_saved_placement()` calls this helper to pull saved rects back into `rcWork`.
/// ```
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Pick an online monitor for `rect` (`MonitorFromRect`):
/// │    "Intersects" means `rect` overlaps a monitor's screen area by at least 1 pixel.
/// │    Think of all monitors stitched together as one big canvas:
/// │
/// │    Primary (0..1920)            Secondary (1920..3840)
/// │    ┌───────────────────┐      ┌───────────────────┐
/// │    │                   │      │                   │
/// │    │             ┌─────┼──┐   │     ┌────────┐    │
/// │    │             │  A  │  │   │     │   B    │    │
/// │    │             └─────┼──┘   │     └────────┘    │
/// │    └───────────────────┘      └───────────────────┘
/// │
/// │    ├── Inside one monitor (or touching a corner) -> uses that monitor.
/// │    ├── Straddles two monitors (like A above, overlapping both primary and secondary)
/// │    │     -> uses whichever monitor has the larger overlapping area.
/// │    └── Overlaps NO online monitor (like B above, saved on a secondary monitor that
/// │          was later unplugged) -> `MONITOR_DEFAULTTOPRIMARY` selects the primary
/// │          monitor's `rcWork`, so step 4 pulls the window back into primary.
/// │
/// ├── 2. Query its usable work area (`GetMonitorInfoW` -> `info.rcWork`, excludes taskbar):
/// │    └── Fail -> return `rect` untouched.
/// │
/// ├── 3. Compute the max allowed `(left, top)` origin (`max_x`, `max_y`):
/// │    (Example: 1920 × 1080 monitor minus 40px bottom taskbar -> `rcWork` is `0..1920` × `0..1040`;
/// │     window size is `width = 1000`, `height = 600`.)
/// │    ├── `max_x = (work.right - width).max(work.left)`   (e.g. `1920 - 1000 = 920`)
/// │    └── `max_y = (work.bottom - height).max(work.top)`  (e.g. `1040 - 600 = 440`)
/// │        (`.max(work.left/top)` keeps the window's top-left corner / title bar pinned at
/// │         the work area origin when window > screen, and also avoids `clamp()` panicking
/// │         on `min > max`.)
/// │
/// └── 4. Clamp `(left, top)` into `[work.left..=max_x]` / `[work.top..=max_y]`:
///      ├── Using the example above (`[0..=920]` for x, `[0..=440]` for y):
///      │   ├── `left = -500` -> `0`    (off left edge -> pulled right to 0)
///      │   ├── `left = 300`  -> `300`  (already inside -> unchanged)
///      │   └── `left = 2200` -> `920`  (off right edge -> pulled left to 920)
///      └── Rebuild `RECT { left: x, top: y, right: x + width, bottom: y + height }`
///          (moves the window back on-screen without changing its size).
/// ```
fn clamp_rect_to_work_area(rect: RECT) -> RECT {
    let monitor = unsafe { MonitorFromRect(&raw const rect, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return rect;
    }

    let work = info.rcWork;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);

    let x = rect.left.clamp(work.left, max_x);
    let y = rect.top.clamp(work.top, max_y);

    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

/// Converts a `WINDOWPLACEMENT::rcNormalPosition` (workspace coordinates) into screen coordinates.
///
/// ```text
/// Example (taskbar docked on the left, 60px wide):
///
///   ┌────┬──────────────────────────┐
///   │    │                          │
///   │ T  │  * work area (0, 0)      │  <- GetWindowPlacement starts here (left = 0)
///   │ A  │                          │
///   │ S  │                          │
///   │ K  │                          │
///   │60px│                          │
///   └────┴──────────────────────────┘
///   ▲
///   screen (0, 0)                      <- SetWindowPos starts here (needs left = 60)
///
/// We're only shifting the `(0, 0)` origin back — not resizing the window.
/// A 1000x600 window is still 1000x600 no matter where the taskbar is.
///
/// - Taskbar on left/top:     pushes `(0, 0)` right/down -> add that distance back.
/// - Taskbar on right/bottom: `(0, 0)` didn't move at all -> numbers don't change,
///                            so we never need to look at `right`/`bottom`.
///
/// offset_x = rcWork.left - rcMonitor.left  (+taskbar width (+60) if on the left, else 0)
/// offset_y = rcWork.top  - rcMonitor.top   (+taskbar height (+60) if on the top, else 0)
///
/// Add the same `(offset_x, offset_y)` to all four edges (`left`, `top`, `right`, `bottom`)
/// to move the window without changing its width or height.
/// ```
fn workspace_rect_to_screen_rect(wp_rect: RECT) -> RECT {
    let monitor = unsafe { MonitorFromRect(&raw const wp_rect, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return wp_rect;
    }

    let offset_x = info.rcWork.left - info.rcMonitor.left;
    let offset_y = info.rcWork.top - info.rcMonitor.top;

    RECT {
        left: wp_rect.left + offset_x,
        top: wp_rect.top + offset_y,
        right: wp_rect.right + offset_x,
        bottom: wp_rect.bottom + offset_y,
    }
}

/// Computes a default-sized window rectangle centered within the primary monitor's work area.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Scale default window dimensions to the primary monitor DPI (`system_dpi()`):
/// │    └── Computes the actual pixel size from `DEFAULT_WINDOW_WIDTH` / `DEFAULT_WINDOW_HEIGHT`.
/// │
/// ├── 2. Identify the primary monitor (`MonitorFromPoint` at `(0, 0)`):
/// │    └── `MONITOR_DEFAULTTOPRIMARY` guarantees a primary monitor handle instead of
/// │        `NULL` if `(0, 0)` doesn't land on any display.
/// │
/// ├── 3. Query monitor bounds & strip out the taskbar (`GetMonitorInfoW`):
/// │    ├── Why `rcWork` instead of `rcMonitor`?
/// │    │   `rcMonitor` includes the taskbar; centering against it pushes the bottom edge onto
/// │    │   the taskbar. `rcWork` explicitly strips out the taskbar and docked toolbars.
/// │    └── Defensive bailout: if querying monitor info fails, place at `(0, 0)`.
/// │
/// └── 4. Centering arithmetic + virtual-canvas offset + safety clamping:
///      ├── `x = (work.left + (work.right - work.left - width) / 2).max(work.left)`
///      ├── `y = (work.top + (work.bottom - work.top - height) / 2).max(work.top)`
///      ├── Why add `work.left` / `work.top`?
///      │   `(work.right - work.left - width) / 2` only calculates the centering margin,
///      │   and the usable work area's top-left corner isn't always `(0, 0)`:
///      │   - Taskbar on bottom: starts at `(0, 0)` (`work.left = 0, work.top = 0`)
///      │   - Taskbar on left (e.g. 60px wide) or top (e.g. 40px tall): starts at `(60, 0)` or `(0, 40)`
///      │   - Multi-monitor: a secondary display can start at `(1920, 0)` or even negative coordinates
///      │   Adding `work.left` / `work.top` anchors the margin to the work area's real origin.
///      └── Why clamp with `.max(work.left)` / `.max(work.top)`?
///          Even if the window is larger than the work area (making the margin negative),
///          the computed starting point can never be smaller than `work.left` / `work.top`,
///          keeping the title bar pinned inside the top-left edge so it's always reachable.
/// ```
fn centered_default_rect() -> RECT {
    let dpi = system_dpi();
    let width = DEFAULT_WINDOW_WIDTH * dpi / BASE_DPI;
    let height = DEFAULT_WINDOW_HEIGHT * dpi / BASE_DPI;

    let origin = POINT { x: 0, y: 0 };
    let monitor = unsafe { MonitorFromPoint(origin, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        log::warn!("GetMonitorInfoW failed while computing centered default rect");
        // Without `rcWork` we can't compute a center, so fall back to `(0, 0)` with the
        // calculated default size so the window still opens and stays reachable.
        return RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
    }

    let work = info.rcWork;
    let x = (work.left + (work.right - work.left - width) / 2).max(work.left);
    let y = (work.top + (work.bottom - work.top - height) / 2).max(work.top);

    RECT {
        left: x,
        top: y,
        // `x` / `y` are just the top-left corner, so add `width` / `height` to get the bottom-right corner.
        right: x + width,
        bottom: y + height,
    }
}

/// Shifts `base_rect` diagonally down-right by 1 cascade step within its monitor's work area.
///
/// # How it works
///
/// ```text
/// │
/// ├── 1. Find which monitor holds `base_rect` (`MonitorFromRect`):
/// │    └── Falls back to primary monitor via `MONITOR_DEFAULTTOPRIMARY`.
/// │
/// ├── 2. Fill `MONITORINFO` (`GetMonitorInfoW`):
/// │    └── Populates `rcMonitor`, `rcWork`, `dwFlags`. We only use `info.rcWork` (screen minus taskbar).
/// │        Fail -> warn & return `base_rect`.
/// │
/// ├── 3. Ask Windows how tall 1 step should be (`step_size`):
/// │    └── `SM_CYCAPTION + SM_CYSIZEFRAME + SM_CXPADDEDBORDER` at `monitor_dpi(monitor)`
/// │        (e.g. ~31px at 96 DPI) = title bar + top border height, so the anchor window's
/// │        title bar stays visible. If `<= 0` -> return `base_rect`.
/// │
/// ├── 4. Calculate the max allowed `left` / `top` starting point (`max_x`, `max_y`):
/// │    ├── `max_x = (work.right - width).max(work.left)`  (beyond this -> right edge overflows `rcWork`)
/// │    └── `max_y = (work.bottom - height).max(work.top)`  (beyond this -> bottom edge overflows `rcWork` / taskbar)
/// │        (`.max(work.left/top)` clamps to the origin if the window is wider/taller than `rcWork`.)
/// │        (See `assets/window-cascade/cascade-max-x.png` and `assets/window-cascade/cascade-max-y.png`)
/// │
/// └── 5. Shift +1 step down-right with a two-level wrap rule:
///      ├── Screen work area (excluding taskbar):
///      │   ┌──────────────────────────────────┐
///      │   │ [1]   [6]                        │  ← [5] hits the bottom edge, so [6] jumps
///      │   │   [2]   [7]                      │    back to the top while x keeps advancing right
///      │   │     [3]   [8]                    │
///      │   │       [4]   [9]                  │  ← if the next step hits the right edge,
///      │   │         [5]   [10]               │    reset back to [1] at the top-left corner
///      │   └──────────────────────────────────┘
///      ├── Normal case (e.g. anchor at `(100, 100)`, `step_size = 31`, `max_x = 920`, `max_y = 440`):
///      │   `x = 131`, `y = 131` (fits -> keep it).
///      ├── Level 1: hit the bottom edge (vertical overflow, `y > max_y` or `y < work.top`):
///      │   pull `y` back to `work.top`, while still advancing `x` right by 1 step
///      │   (starts a new diagonal column from the top).
///      ├── Level 2: hit the right edge (horizontal overflow, `x > max_x` or `x < work.left`):
///      │   reset both `x = work.left` and `y = work.top`
///      │   (screen is full -> restart cascading from the top-left corner).
///      └── (Note: `y < work.top` and `x < work.left` are edge-case guards — if the anchor window
///           was previously dragged off the top/left edge and stays negative after +1 step,
///           the same pull-back rule brings it back inside the work area.)
/// ```
fn cascade_rect(base_rect: RECT) -> RECT {
    let monitor = unsafe { MonitorFromRect(&raw const base_rect, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        log::warn!("GetMonitorInfoW failed while cascading window rect");
        return base_rect;
    }

    let dpi = monitor_dpi(monitor) as u32;
    let step_size = unsafe {
        GetSystemMetricsForDpi(SM_CYCAPTION, dpi)
            + GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    };
    if step_size <= 0 {
        return base_rect;
    }

    let work = info.rcWork;
    let width = base_rect.right - base_rect.left;
    let height = base_rect.bottom - base_rect.top;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);

    let mut x = base_rect.left + step_size;
    let mut y = base_rect.top + step_size;
    if y < work.top || y > max_y {
        y = work.top;
    }
    if x < work.left || x > max_x {
        x = work.left;
        y = work.top;
    }

    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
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
