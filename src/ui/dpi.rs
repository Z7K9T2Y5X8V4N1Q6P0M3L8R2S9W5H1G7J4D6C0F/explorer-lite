//! DPI query helpers.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};

/// Standard 100% scaling baseline DPI on Windows.
pub const BASE_DPI: i32 = 96;

/// Returns the system DPI, falling back to [`BASE_DPI`] if the API returns 0.
pub fn system_dpi() -> i32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 { BASE_DPI } else { dpi as i32 }
}

/// Returns the DPI for `hwnd`, falling back to [`BASE_DPI`] if the API returns 0.
pub fn window_dpi(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi as i32 }
}
