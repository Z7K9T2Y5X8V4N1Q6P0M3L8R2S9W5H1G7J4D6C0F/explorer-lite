//! Win32 window management and safe message routing.

use crate::core::theme;
use crate::ui::dpi::{BASE_DPI, window_dpi};
use std::cell::Cell;
use windows::Win32::Foundation::{FALSE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoW, GetUserDefaultUILanguage, LOCALE_IREADINGLAYOUT,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, FillRect, HBRUSH, HDC, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
    RDW_UPDATENOW, RedrawWindow, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WindowsProgramming::MulDiv;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, EnumChildWindows, GCLP_HBRBACKGROUND, GWLP_USERDATA,
    GetClientRect, GetMessageW, GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MINMAXINFO, MSG,
    PostQuitMessage, RegisterClassExW, SHOW_WINDOW_CMD, SendMessageW, SetClassLongPtrW,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, WA_INACTIVE, WM_ACTIVATE,
    WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_NCDESTROY,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER, WNDCLASSEXW,
    WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_LAYOUTRTL, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, PCWSTR, Result, w};

const WINDOW_CLASS_NAME: PCWSTR = w!("ExplorerLiteWClass");

pub(crate) const DEFAULT_WINDOW_WIDTH: i32 = 1139;
pub(crate) const DEFAULT_WINDOW_HEIGHT: i32 = 600;

const BASE_MIN_TRACK_WIDTH: i32 = 161;
const BASE_MIN_TRACK_HEIGHT: i32 = 243;

thread_local! {
    /// Tracks the last theme polarity applied on the current window thread so every window
    /// independently reacts to `WM_SETTINGCHANGE("ImmersiveColorSet")` in multi-window processes.
    static WINDOW_DARK_MODE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Represents state and callbacks associated with a Win32 window.
pub trait WindowHandler {
    /// Called when the window receives `WM_CREATE`.
    fn on_create(&mut self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }

    /// Called when the window size changes.
    fn on_size(&mut self, _hwnd: HWND, _width: i32, _height: i32) {}

    /// Called when the window becomes active (`WM_ACTIVATE` with a non-`WA_INACTIVE` state).
    fn on_activate(&mut self, _hwnd: HWND) {}

    /// Called when the window receives `WM_CLOSE`. Return `true` to suppress default destruction.
    fn on_close(&mut self, _hwnd: HWND) -> bool {
        false
    }

    /// Called for custom application messages (`WM_APP..`).
    fn on_app_message(&mut self, _hwnd: HWND, _msg: u32) {}

    /// Called when the window is about to be destroyed.
    fn on_destroy(&mut self, _hwnd: HWND) {}

    /// Called when the system theme (`ImmersiveColorSet`) changes.
    fn on_theme_changed(&mut self, _hwnd: HWND) {}

    /// Called when a window timer (`WM_TIMER`) fires.
    fn on_timer(&mut self, _hwnd: HWND, _timer_id: usize) {}

    /// Called by the message loop before `TranslateMessage`/`DispatchMessageW`.
    ///
    /// Return `true` if the message was consumed as an accelerator and should not be dispatched.
    fn translate_accelerator(&self, _hwnd: HWND, _msg: &MSG) -> bool {
        false
    }
}

/// A safe wrapper around a top-level native Win32 window.
pub struct MainWindow<H: WindowHandler> {
    hwnd: HWND,
    handler: Box<H>,
}

impl<H: WindowHandler + 'static> MainWindow<H> {
    /// Creates a new (initially hidden) top-level window bound to the provided handler.
    pub fn create(handler: H) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(None)? };
        let hinstance = HINSTANCE(instance.0);

        let wnd_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(Self::wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            hbrBackground: class_background_brush(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS_NAME,
            hIconSm: HICON::default(),
        };

        // Ignore failure if class already registered
        unsafe {
            let _ = RegisterClassExW(&raw const wnd_class);
        }

        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let mut ex_style = WS_EX_APPWINDOW | WS_EX_WINDOWEDGE;
        if is_ui_rtl() {
            // Mirror the main window and its Shell children on RTL UI languages (e.g., Arabic, Hebrew).
            ex_style |= WS_EX_LAYOUTRTL;
        }

        // Pin the handler on the heap so its memory address stays stable, then pass its
        // raw pointer to CreateWindowExW via lpCreateParams. It will be picked up inside
        // WM_CREATE and bound to GWLP_USERDATA so the wnd_proc can access it on every message.
        let mut boxed_handler = Box::new(handler);
        let handler_ptr = &raw mut *boxed_handler;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                WINDOW_CLASS_NAME,
                PCWSTR::null(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                Some(hinstance),
                Some(handler_ptr.cast()),
            )? // -> on_create()
        };

        Ok(Self {
            hwnd,
            // Stores the handler right on ourselves so it lives and dies together with
            // MainWindow—Rust handles all the cleanup for us.
            handler: boxed_handler,
        })
    }

    /// Returns the underlying native window handle.
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Runs the standard Win32 message loop until `WM_QUIT` is received.
    pub fn run_message_loop(&self) -> Result<i32> {
        let mut msg = MSG::default();
        loop {
            let ret = unsafe { GetMessageW(&raw mut msg, None, 0, 0).0 };
            match ret {
                0 => break,
                -1 => return Err(windows::core::Error::from_thread()),
                _ => {
                    // Let the active shell view consume navigation/editing accelerators (e.g., Ctrl+C, F5, Delete)
                    // before normal character translation and dispatching to the focused window.
                    if !self.handler.translate_accelerator(self.hwnd, &msg) {
                        unsafe {
                            let _ = TranslateMessage(&raw const msg);
                            DispatchMessageW(&raw const msg);
                        }
                    }
                }
            }
        }

        Ok(msg.wParam.0 as i32)
    }

    /// Static Window Procedure that routes events safely to the user handler.
    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_GETMINMAXINFO
            && let Some(mmi) = unsafe { (lparam.0 as *mut MINMAXINFO).as_mut() }
        {
            let dpi = window_dpi(hwnd);
            // Scale base tracking size to current DPI with automatic integer rounding via `MulDiv`.
            unsafe {
                mmi.ptMinTrackSize.x = MulDiv(BASE_MIN_TRACK_WIDTH, dpi, BASE_DPI);
                mmi.ptMinTrackSize.y = MulDiv(BASE_MIN_TRACK_HEIGHT, dpi, BASE_DPI);
            }
            return LRESULT(0);
        }

        if msg == WM_CREATE
            && let Some(create_struct) = unsafe { (lparam.0 as *const CREATESTRUCTW).as_ref() }
        {
            // Record this window thread's initial theme state so subsequent `WM_SETTINGCHANGE`
            // broadcasts can accurately detect when the theme actually changes for this window.
            WINDOW_DARK_MODE.with(|slot| slot.set(Some(theme::is_dark_mode())));

            // Because `wnd_proc` is called across FFI, it can't capture our `handler` (e.g. `AppController`)
            // directly. `MainWindow::create` passes the pointer in via `lpCreateParams`; stash it in
            // `GWLP_USERDATA` here so later messages can pull it back out (cleared in `WM_NCDESTROY`).
            let handler_ptr = create_struct.lpCreateParams.cast::<H>();
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, handler_ptr as isize) };
            if let Some(handler) = unsafe { handler_ptr.as_mut() }
                && let Err(err) = handler.on_create(hwnd)
            {
                log::error!("Failed to initialize window in WM_CREATE: {err:?}");
                // Returning -1 tells Windows to abort window creation; the system will
                // automatically destroy the half-baked window and make CreateWindowExW return NULL.
                // REF: https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-create#return-value
                return LRESULT(-1);
            }
            return LRESULT(0);
        }

        let handler_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut H };
        if let Some(handler) = unsafe { handler_ptr.as_mut() } {
            match msg {
                // Handle dark-mode erases for uncovered main-window areas (e.g., top address bar
                // strip before it attaches or during async resize lag).
                // Shell child controls (IExplorerBrowser / file view) are covered separately by
                // `hooked_def_window_proc_w` in `src/core/hook/dark_draw.rs`.
                // (Light mode falls through to DefWindowProcW using `class_background_brush()`.)
                WM_ERASEBKGND => {
                    if wparam.0 != 0
                        && theme::is_dark_mode()
                        && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
                    {
                        let mut rect = RECT::default();
                        if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_ok() {
                            let hdc = HDC(wparam.0 as *mut _);
                            unsafe { FillRect(hdc, &raw const rect, brush) };
                            // "An application should return nonzero if it erases the background; otherwise, it should return zero."
                            // Returning nonzero (1) informs the system that the background has been handled,
                            // preventing Windows from repainting the area with its default white brush.
                            // REF: https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-erasebkgnd#return-value
                            return LRESULT(1);
                        }
                    }
                }
                WM_SETTINGCHANGE => {
                    // Handles system dark/light theme hot-switching:
                    //
                    // Why we need BOTH `DARK_MODE` (global) and `WINDOW_DARK_MODE` (per-thread):
                    // - `DARK_MODE` tells painting hooks (`hook.rs`) what color the system is NOW.
                    // - It does NOT tell each window whether THIS window has already repainted for it.
                    // - Without `WINDOW_DARK_MODE`, we'd either:
                    //   1. Trust `refresh_dark_mode_state()`'s return value -> in multi-window processes,
                    //      the first window flips `DARK_MODE` and gets `true`, while later windows see the
                    //      already-updated value, get `false`, and never refresh.
                    //   2. Skip the check and refresh unconditionally -> duplicate broadcasts where
                    //      dark/light mode did not actually change would flicker and needlessly
                    //      rebuild `ShellBrowser`.
                    //
                    // ```text
                    // WM_SETTINGCHANGE
                    // ├── 1. is_immersive_color_set_change(lparam)?
                    // │    └──> false -> ignore (unrelated change: font, locale, wallpaper, etc.)
                    // │
                    // ├── 2. theme::refresh_dark_mode_state()
                    // │    └──> Reads `AppsUseLightTheme` and updates global `DARK_MODE` (return value ignored).
                    // │
                    // ├── 3. Check this window's own memo (`WINDOW_DARK_MODE`):
                    // │    └──> `slot.replace(Some(current))` stores the new value and returns the OLD value.
                    // │         Since `WM_CREATE` already saved the initial theme state, if `old != Some(current)`
                    // │         then this window's theme definitely changed.
                    // │         └──> false -> skip (already applied or duplicate broadcast)
                    // │
                    // └── 4. true -> apply new theme.
                    // ```
                    if is_immersive_color_set_change(lparam) {
                        let _ = theme::refresh_dark_mode_state();

                        let current = theme::is_dark_mode();
                        let changed = WINDOW_DARK_MODE.with(|slot| {
                            slot.replace(Some(current))
                                                            // compare
                                                            != Some(current)
                        });
                        if changed {
                            refresh_window_theme(hwnd, lparam);
                            handler.on_theme_changed(hwnd);
                        }
                    }
                }
                WM_ACTIVATE => {
                    // Win32 packs two 16-bit values into `wParam` for `WM_ACTIVATE`:
                    // - Low 16 bits (`LOWORD`): activation state (0 = WA_INACTIVE, 1 = WA_ACTIVE, 2 = WA_CLICKACTIVE).
                    // - High 16 bits (`HIWORD`): non-zero if the window is minimized.
                    // Keep only the low 16 bits so the minimized flag never causes a false match.
                    let state = wparam.0 as u16;
                    if state != WA_INACTIVE as u16 {
                        handler.on_activate(hwnd);
                    }
                }
                WM_SIZE => {
                    let width = (lparam.0 as i16) as i32;
                    let height = (lparam.0 >> 16) as i16 as i32;
                    handler.on_size(hwnd, width, height);
                    return LRESULT(0);
                }
                WM_TIMER => {
                    handler.on_timer(hwnd, wparam.0);
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    if handler.on_close(hwnd) {
                        return LRESULT(0);
                    }
                }
                WM_DESTROY => {
                    handler.on_destroy(hwnd);
                    unsafe {
                        PostQuitMessage(0);
                    }
                    return LRESULT(0);
                }
                WM_NCDESTROY => unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                },
                msg if msg >= WM_APP => {
                    handler.on_app_message(hwnd, msg);
                    return LRESULT(0);
                }
                _ => {}
            }
        }

        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

impl<H: WindowHandler> Drop for MainWindow<H> {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() && unsafe { IsWindow(Some(self.hwnd)).as_bool() } {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Returns `true` when the user's Windows UI language uses right-to-left reading layout
/// (e.g., Arabic, Hebrew, Persian, Urdu).
fn is_ui_rtl() -> bool {
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    let mut buf = [0u16; 8];
    // `LOCALE_IREADINGLAYOUT`: 0 = LTR, 1 = RTL, 2 = vertical RTL, 3 = vertical LTR.
    // Without `LOCALE_RETURN_NUMBER`, `GetLocaleInfoW` writes a NUL-terminated UTF-16 string
    // into `buf` and returns the number of `u16` chars written (including the trailing `\0`):
    // - Success (RTL, e.g. Arabic): `buf` = ['1', '\0', ...] -> `len = 2`
    // - Success (LTR, e.g. English/Chinese): `buf` = ['0', '\0', ...] -> `len = 2`
    // - Failure: nothing written -> `len = 0`
    let len = unsafe { GetLocaleInfoW(u32::from(lang_id), LOCALE_IREADINGLAYOUT, Some(&mut buf)) };
    // `len >= 2` ensures the call succeeded and wrote at least 1 digit + `\0`;
    // `buf[0] == b'1' as u16` checks that the digit is `'1'` (horizontal RTL).
    len >= 2 && buf[0] == b'1' as u16
}

/// Returns `true` if `WM_SETTINGCHANGE` indicates a system dark/light theme switch (`ImmersiveColorSet`).
fn is_immersive_color_set_change(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    let name = PCWSTR(lparam.0 as *const u16);

    unsafe { name.as_wide() == w!("ImmersiveColorSet").as_wide() }
}

fn class_background_brush() -> HBRUSH {
    if theme::is_dark_mode()
        // Provides a real dark `HBRUSH` in dark mode (so `win32k` never flashes a light
        // system brush before `WM_ERASEBKGND` runs).
        && let Some(brush) = theme::dark_sys_color_brush(COLOR_BTNFACE.0)
    {
        brush
    } else {
        HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _)
    }
}

fn refresh_window_theme(hwnd: HWND, setting_lparam: LPARAM) {
    unsafe extern "system" fn notify_child(child: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let _ = SendMessageW(child, WM_SYSCOLORCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(child, WM_THEMECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            // `WM_SETTINGCHANGE` relies on `lParam` to determine which specific setting has changed
            // (in this case, pointing to "ImmersiveColorSet" for dark/light theme toggles).
            // Forward the original `lparam` received from the system so child controls can recognize
            // the theme change and refresh their appearance accordingly.
            //
            // "lParam: ...is a pointer to a string that indicates the area containing the system parameter that was changed."
            // REF: https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-settingchange#parameters
            let _ = SendMessageW(child, WM_SETTINGCHANGE, Some(WPARAM(0)), Some(lparam));
        }

        TRUE
    }

    unsafe {
        SetClassLongPtrW(
            hwnd,
            GCLP_HBRBACKGROUND,
            class_background_brush().0 as isize,
        );
        let _ = EnumChildWindows(Some(hwnd), Some(notify_child), setting_lparam);
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW | RDW_FRAME,
        );
    }
}

/// Reveals the window using DWM Cloaking to achieve zero-flicker cold startup.
///
/// # Why this exists (Prevent Startup White Flash)
/// In short: **Tell DWM to hold off painting the blank intermediate frames until
/// `UpdateWindow` has fully finished rendering the UI.**
///
/// Under classical Win32, `ShowWindow` immediately exposes the unpainted window surface
/// to DWM composition before our heavy Shell components (`IExplorerBrowser` and
/// `IFileOpenDialog`) finish their first paint, causing a brief white flash.
///
/// Cloaking the window keeps DWM from drawing it during this layout/paint window,
/// ensuring the complete dark UI is presented in one clean shot.
///
/// # Execution Pipeline
///
/// ```text
///  Win32 Window Manager          DWM Compositor            Display / Screen
///        (CPU)                        (GPU)                     (User Eye)
///          │                            │                            │
///   [1] DWMWA_CLOAK = TRUE              │                            │
///   ───────────────────────────────► ┌──────┐                        │
///                                    │CLOAK │                        │
///                                    │ACTIVE│                        │
///   [2] ShowWindow(SW_SHOW...)       └──────┘                        │
///   ──► Window logically visible        │                            │
///       (Geometry & HWND active)        │     (DWM drops window      │
///          │                            │      from composition)     │
///          ▼                            │             │              │
///   [3] UpdateWindow()                  │             ▼              │
///   ──► Synchronous WM_PAINT            │        [ INVISIBLE ] ──────►  Nothing changes!
///       Children layout & render dark   │      (No white flash)         (Screen stays clean)
///       surfaces into backbuffer        │                            │
///          │                            │                            │
///          ▼                            ▼                            │
///   [4] DwmFlush() ───────────────► Wait for VSync /                 │
///                                   GPU drain &                      │
///                                   commit backbuffer                │
///                                       │                            │
///   [5] DWMWA_CLOAK = FALSE             ▼                            │
///   ───────────────────────────────► ┌──────┐                        │
///                                    │CLOAK │                        │
///                                    │OFF!  │                        │
///                                    └──────┘                        ▼
///                                       │                      [ PERFECT FRAME ]
///                                       └────────────────────► Fully painted dark UI
///                                                              appears instantaneously!
/// ```
pub(crate) fn reveal_window(hwnd: HWND, show_cmd: SHOW_WINDOW_CMD, bring_to_front: bool) {
    unsafe {
        let cloaked = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            std::ptr::from_ref(&TRUE).cast(),
            size_of::<BOOL>() as u32,
        )
        .is_ok();

        let _ = ShowWindow(hwnd, show_cmd);
        let _ = UpdateWindow(hwnd);

        if cloaked {
            let _ = DwmFlush();
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                std::ptr::from_ref(&FALSE).cast(),
                size_of::<BOOL>() as u32,
            );
        }

        if bring_to_front {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
