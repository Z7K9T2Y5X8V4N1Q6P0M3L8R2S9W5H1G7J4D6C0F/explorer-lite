//! Win32 window management and safe message routing.

use crate::ui::dpi::{BASE_DPI, system_dpi, window_dpi};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HCURSOR, HICON,
    IsWindow, MINMAXINFO, MSG, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW,
    TranslateMessage, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_GETMINMAXINFO, WM_NCDESTROY,
    WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, Result, w};

const WINDOW_CLASS_NAME: PCWSTR = w!("ExplorerLiteWClass");
const DEFAULT_WINDOW_TITLE: PCWSTR = w!("Explorer Lite");
const DEFAULT_WINDOW_WIDTH: i32 = 1139;
const DEFAULT_WINDOW_HEIGHT: i32 = 600;
const BASE_MIN_TRACK_WIDTH: i32 = 161;
const BASE_MIN_TRACK_HEIGHT: i32 = 243;

/// Represents state and callbacks associated with a Win32 window.
pub trait WindowHandler {
    /// Called when the window receives `WM_CREATE`.
    fn on_create(&mut self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }

    /// Called when the window size changes.
    fn on_size(&mut self, _hwnd: HWND, _width: i32, _height: i32) {}

    /// Called when the window receives `WM_CLOSE`. Return `true` to suppress default destruction.
    fn on_close(&mut self, _hwnd: HWND) -> bool {
        false
    }

    /// Called for custom application messages (`WM_APP..`).
    fn on_app_message(&mut self, _hwnd: HWND, _msg: u32) {}

    /// Called when the window is about to be destroyed.
    fn on_destroy(&mut self, _hwnd: HWND) {}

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
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: WINDOW_CLASS_NAME,
            hIconSm: HICON::default(),
        };

        // Ignore failure if class already registered
        unsafe {
            let _ = RegisterClassExW(&raw const wnd_class);
        }

        let dpi = system_dpi();
        let default_width = DEFAULT_WINDOW_WIDTH * dpi / BASE_DPI;
        let default_height = DEFAULT_WINDOW_HEIGHT * dpi / BASE_DPI;

        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let ex_style = WS_EX_APPWINDOW | WS_EX_WINDOWEDGE;

        // Pin the handler on the heap so its memory address stays stable, then pass its
        // raw pointer to CreateWindowExW via lpCreateParams. It will be picked up inside
        // WM_CREATE and bound to GWLP_USERDATA so the wnd_proc can access it on every message.
        let mut boxed_handler = Box::new(handler);
        let handler_ptr = &raw mut *boxed_handler;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                WINDOW_CLASS_NAME,
                DEFAULT_WINDOW_TITLE,
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                default_width,
                default_height,
                None,
                None,
                Some(hinstance),
                Some(handler_ptr.cast()),
            )?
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
        unsafe {
            while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
                // Let the active shell view consume navigation/editing accelerators (e.g., Ctrl+C, F5, Delete)
                // before normal character translation and dispatching to the focused window.
                if !self.handler.translate_accelerator(self.hwnd, &msg) {
                    let _ = TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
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
            mmi.ptMinTrackSize.x = (BASE_MIN_TRACK_WIDTH * dpi + BASE_DPI / 2) / BASE_DPI;
            mmi.ptMinTrackSize.y = (BASE_MIN_TRACK_HEIGHT * dpi + BASE_DPI / 2) / BASE_DPI;
            return LRESULT(0);
        }

        if msg == WM_CREATE
            && let Some(create_struct) = unsafe { (lparam.0 as *const CREATESTRUCTW).as_ref() }
        {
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
                WM_SIZE => {
                    let width = (lparam.0 as i16) as i32;
                    let height = (lparam.0 >> 16) as i16 as i32;
                    handler.on_size(hwnd, width, height);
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
