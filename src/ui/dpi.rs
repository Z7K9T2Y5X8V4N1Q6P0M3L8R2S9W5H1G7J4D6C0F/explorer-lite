//! DPI query helpers.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};

/// Standard 100% scaling baseline DPI on Windows.
pub const BASE_DPI: i32 = 96;

/// Returns the primary monitor's system-wide DPI.
///
/// # When to use this?
/// Only BEFORE the window is created! (before you even have an HWND)
///
/// When calling `CreateWindowExW`, you don't have an `HWND` yet. At this stage,
/// you can only use this function to get the primary screen's scale to estimate
/// a decent default window size for first-time users.
///
/// Once the window exists, stop using this and switch to [`window_dpi`].
pub fn system_dpi() -> i32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 { BASE_DPI } else { dpi as i32 }
}

/// Returns the actual DPI of the monitor where `hwnd` is currently sitting.
///
/// # When to use this?
/// Everywhere else, as long as you have an `hwnd` in hand!
///
/// Users often have multiple monitors with mixed scales (e.g., a 200% 4K laptop
/// screen plugged into a 100% 1080p desktop monitor). This function tracks which
/// screen the window is actually on, so min/max tracking, address bar sizing,
/// and runtime layout never look broken or stretched.
pub fn window_dpi(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi as i32 }
}

/// Returns the effective DPI of the given monitor handle, falling back to [`system_dpi`].
///
/// Useful when computing placement coordinates before a window `HWND` exists (e.g., on the
/// IPC coordinator thread while spawning a new window).
///
/// # Flow
///
/// ```text
/// monitor_dpi(monitor)
/// │
/// ├── Query `GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)`
/// │    ├── `MDT_EFFECTIVE_DPI`: the actual scaling value Windows uses in Display Settings
/// │    │     (e.g., 100% = 96, 150% = 144).
/// │    │
/// │    ├── `.is_ok()` && `dpi_x != 0` -> return `dpi_x as i32`
/// │    │     (normal path: valid monitor DPI; `dpi_x != 0` guards against
/// │    │      broken/unusual drivers returning 0 and causing div-by-zero or 0-sized layout)
/// │    │
/// │    └── `Err` (invalid handle / OS error) or `dpi_x == 0`
/// │          -> fallback to `system_dpi()` (primary monitor DPI)
/// ```
pub fn monitor_dpi(monitor: HMONITOR) -> i32 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }
        .is_ok()
        && dpi_x != 0
    {
        dpi_x as i32
    } else {
        system_dpi()
    }
}
