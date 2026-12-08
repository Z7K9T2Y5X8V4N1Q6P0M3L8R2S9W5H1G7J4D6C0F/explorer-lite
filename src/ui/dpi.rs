//! DPI query helpers.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};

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
