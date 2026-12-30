//! System dark mode detection and Classic Dark color palette management.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, HBRUSH};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

const SYS_COLOR_COUNT: usize = 31;

static DARK_MODE: AtomicBool = AtomicBool::new(false);
static DARK_BRUSHES: OnceLock<[usize; SYS_COLOR_COUNT]> = OnceLock::new();

thread_local! {
    static DARK_HOOKS_ALLOWED_ON_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Packs (r, g, b) into a Win32 `COLORREF` (0x00BBGGRR).
pub(crate) const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// Classic Dark palette indexed by Win32 `COLOR_*` (`0..=30`), using layered OLED pure black (`#000000`).
const DARK_PALETTE: [u32; SYS_COLOR_COUNT] = [
    rgb(0x1A, 0x1A, 0x1A), // 0: COLOR_SCROLLBAR
    rgb(0x00, 0x00, 0x00), // 1: COLOR_BACKGROUND
    rgb(0x0C, 0x0C, 0x0C), // 2: COLOR_ACTIVECAPTION
    rgb(0x00, 0x00, 0x00), // 3: COLOR_INACTIVECAPTION
    rgb(0x0C, 0x0C, 0x0C), // 4: COLOR_MENU
    rgb(0x00, 0x00, 0x00), // 5: COLOR_WINDOW
    rgb(0x00, 0x00, 0x00), // 6: COLOR_WINDOWFRAME
    rgb(0xEA, 0xEA, 0xEA), // 7: COLOR_MENUTEXT
    rgb(0xEA, 0xEA, 0xEA), // 8: COLOR_WINDOWTEXT
    rgb(0xFF, 0xFF, 0xFF), // 9: COLOR_CAPTIONTEXT
    rgb(0x2E, 0x2E, 0x2E), // 10: COLOR_ACTIVEBORDER
    rgb(0x18, 0x18, 0x18), // 11: COLOR_INACTIVEBORDER
    rgb(0x00, 0x00, 0x00), // 12: COLOR_APPWORKSPACE
    rgb(0x1E, 0x4E, 0x7A), // 13: COLOR_HIGHLIGHT
    rgb(0xFF, 0xFF, 0xFF), // 14: COLOR_HIGHLIGHTTEXT
    rgb(0x0C, 0x0C, 0x0C), // 15: COLOR_BTNFACE / COLOR_3DFACE
    rgb(0x05, 0x05, 0x05), // 16: COLOR_BTNSHADOW / COLOR_3DSHADOW
    rgb(0x70, 0x70, 0x70), // 17: COLOR_GRAYTEXT
    rgb(0xEA, 0xEA, 0xEA), // 18: COLOR_BTNTEXT
    rgb(0x90, 0x90, 0x90), // 19: COLOR_INACTIVECAPTIONTEXT
    rgb(0x2E, 0x2E, 0x2E), // 20: COLOR_BTNHIGHLIGHT / COLOR_3DHILIGHT
    rgb(0x00, 0x00, 0x00), // 21: COLOR_3DDKSHADOW
    rgb(0x1E, 0x1E, 0x1E), // 22: COLOR_3DLIGHT
    rgb(0xEA, 0xEA, 0xEA), // 23: COLOR_INFOTEXT
    rgb(0x12, 0x12, 0x12), // 24: COLOR_INFOBK
    rgb(0x00, 0x00, 0x00), // 25: (reserved)
    rgb(0x4C, 0xC2, 0xFF), // 26: COLOR_HOTLIGHT
    rgb(0x0C, 0x0C, 0x0C), // 27: COLOR_GRADIENTACTIVECAPTION
    rgb(0x00, 0x00, 0x00), // 28: COLOR_GRADIENTINACTIVECAPTION
    rgb(0x1E, 0x4E, 0x7A), // 29: COLOR_MENUHILIGHT
    rgb(0x0C, 0x0C, 0x0C), // 30: COLOR_MENUBAR
];

/// Refreshes the cached dark mode flag from the Windows registry.
///
/// Returns `true` if the active theme state changed.
pub fn refresh_dark_mode_state() -> bool {
    let next = is_system_dark_mode();
    let prev = DARK_MODE.swap(next, Ordering::AcqRel);

    prev != next
}

/// Reads the Windows user preference (`AppsUseLightTheme`) to determine if Dark Mode is active.
#[must_use]
pub fn is_system_dark_mode() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(PERSONALIZE_KEY)
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .is_ok_and(|val| val == 0)
}

/// Returns whether Classic Dark Mode is currently active for this process.
#[must_use]
pub fn is_dark_mode() -> bool {
    DARK_MODE.load(Ordering::Acquire)
}

/// Whitelists the current thread for process-wide dark mode hooks.
///
/// Only our own UI threads (such as the main window and address bar STA threads)
/// call this function to opt in. Threads spawned by the Windows Shell (e.g., right-click
/// "Properties" sheets) never call this and continue using native light rendering,
/// preventing our dark overrides from polluting external Shell dialogs.
pub fn enable_dark_hooks_for_current_thread() {
    DARK_HOOKS_ALLOWED_ON_THREAD.with(|allowed| allowed.set(true));
}

/// Checks whether dark mode hooks should actually take effect on the current calling thread.
///
/// Acts as a two-way gate that returns `true` only when:
/// 1. Dark mode is globally active in the system (`is_dark_mode()`).
/// 2. The calling thread was explicitly whitelisted via [`enable_dark_hooks_for_current_thread`].
///
/// Every detoured GDI/User32 painting hook (`GetSysColor`, `DrawEdge`, `DrawFrameControl`, etc.)
/// queries this first to strictly isolate dark theme overrides to our own windows without
/// polluting external Shell dialogs.
#[must_use]
pub fn is_dark_mode_for_current_thread() -> bool {
    is_dark_mode() && DARK_HOOKS_ALLOWED_ON_THREAD.with(Cell::get)
}

/// Returns the Classic Dark `COLORREF` value for a Win32 `COLOR_*` index, if valid.
#[must_use]
pub fn dark_sys_color(index: i32) -> Option<u32> {
    usize::try_from(index)
        .ok()
        .and_then(|idx| DARK_PALETTE.get(idx).copied())
}

/// Returns a globally cached solid `HBRUSH` for the given Win32 `COLOR_*` index in Classic Dark Mode.
///
/// # Warning
/// The returned brush is a process-wide shared singleton owned by `DARK_BRUSHES` for the entire
/// application lifetime.
///
/// NOTE: Do NOT call `DeleteObject()` on the returned handle.
/// Destroying this brush will invalidate the global cache and break rendering across other UI controls.
#[must_use]
pub fn dark_sys_color_brush(index: i32) -> Option<HBRUSH> {
    usize::try_from(index)
        .ok()
        .and_then(|idx| {
            let brushes = DARK_BRUSHES.get_or_init(|| {
                let mut arr = [0usize; SYS_COLOR_COUNT];
                for (slot, &color) in arr.iter_mut().zip(DARK_PALETTE.iter()) {
                    let brush = unsafe { CreateSolidBrush(COLORREF(color)) };
                    *slot = brush.0 as usize;
                }

                arr
            });
            brushes.get(idx).copied()
        })
        .filter(|&raw| raw != 0)
        .map(|raw| HBRUSH(raw as *mut _))
}

/// Returns a globally cached solid `HBRUSH` used with `PATINVERT` to dim-highlight
/// pressed scrollbar track areas in dark mode without inverting to bright white.
#[must_use]
pub fn dark_scroll_invert_brush() -> Option<HBRUSH> {
    static INVERT_BRUSH: OnceLock<usize> = OnceLock::new();
    let raw = *INVERT_BRUSH
        .get_or_init(|| unsafe { CreateSolidBrush(COLORREF(rgb(0x22, 0x22, 0x22))) }.0 as usize);

    (raw != 0).then_some(HBRUSH(raw as *mut _))
}
