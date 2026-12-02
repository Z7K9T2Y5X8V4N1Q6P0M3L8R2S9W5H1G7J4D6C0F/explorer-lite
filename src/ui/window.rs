//! Win32 window management and safe message routing.

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MSG, PostQuitMessage, RegisterClassExW,
    SM_CXSCREEN, SM_CYSCREEN, SetWindowLongPtrW, TranslateMessage, WM_APP, WM_CLOSE, WM_CREATE,
    WM_DESTROY, WM_NCDESTROY, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_APPWINDOW,
    WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW,
};
use windows::core::{PCWSTR, Result, w};

const WINDOW_CLASS_NAME: PCWSTR = w!("ExplorerLiteWClass");
const DEFAULT_WINDOW_TITLE: PCWSTR = w!("Explorer Lite");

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
}

/// A safe wrapper around a top-level native Win32 window.
pub struct MainWindow<H: WindowHandler> {
    hwnd: HWND,
    _handler: Box<H>,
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

        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };

        let initial_width = (screen_w * 3 / 4).max(640);
        let initial_height = (screen_h * 3 / 4).max(480);
        let pos_x = (screen_w - initial_width) / 2;
        let pos_y = (screen_h - initial_height) / 2;

        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let ex_style = WS_EX_APPWINDOW | WS_EX_WINDOWEDGE;

        let mut rect = RECT {
            left: 0,
            top: 0,
            right: initial_width,
            bottom: initial_height,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&raw mut rect, style, false, ex_style);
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
                DEFAULT_WINDOW_TITLE,
                style,
                pos_x,
                pos_y,
                rect.right - rect.left,
                rect.bottom - rect.top,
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
            _handler: boxed_handler,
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
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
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
        if msg == WM_CREATE {
            let create_struct = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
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
