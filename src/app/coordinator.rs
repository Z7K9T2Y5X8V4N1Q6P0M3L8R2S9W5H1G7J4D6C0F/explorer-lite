//! Multi-window IPC coordinator and per-window thread runner.

use crate::app::controller::AppController;
use crate::core::com::OleGuard;
use crate::core::hook::HookGuard;
use crate::ui::placement::{
    InitialPlacement, plan_cascaded_placement_from_anchor, plan_cascaded_placement_from_rect,
    plan_first_window_placement,
};
use crate::ui::window::MainWindow;
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_MESSAGE, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CREATE, WM_NCDESTROY, WNDCLASSEXW,
};
use windows::core::{PCWSTR, Result, w};

pub(crate) const WM_APP_NEW_WINDOW: u32 = WM_APP + 100;
const WM_APP_WINDOW_EXITED: u32 = WM_APP + 101;
pub(crate) const WM_APP_WINDOW_ACTIVATED: u32 = WM_APP + 102;

pub(crate) const IPC_WINDOW_CLASS_NAME: PCWSTR =
    w!("ExplorerLiteIpcWClass.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");

struct WindowEntry {
    /// Coordinator-assigned ID for this window (sent back in `WM_APP_WINDOW_ACTIVATED` / `WM_APP_WINDOW_EXITED`).
    id: usize,
    /// Raw `HWND` of the window; `0` until it sends its first `WM_APP_WINDOW_ACTIVATED` message.
    hwnd_raw: usize,
    /// Handle for this window's dedicated UI thread, joined when the window closes.
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct CoordinatorState {
    next_window_id: usize,
    /// Active window roster ordered by most recent activation (the back is the last activated
    /// surviving window, which serves as the live cascade anchor once no spawn is in flight).
    threads: Vec<WindowEntry>,
    /// `(window_id, normal_rect)` of the most recently spawned window while it is still
    /// starting up (before its first `ShowWindow` / `WM_ACTIVATE`).
    ///
    /// Keeping this synchronously reserved rect lets rapid consecutive launches cascade
    /// step-by-step on the coordinator thread instead of waiting for asynchronous HWND reports.
    /// Cleared when that specific window finishes its first activation, when it exits, or when
    /// the user explicitly switches focus to an already-shown window.
    pending_anchor: Option<(usize, RECT)>,
}

impl CoordinatorState {
    pub(crate) fn is_empty(&self) -> bool {
        self.threads.is_empty()
    }

    /// Spawns a new dedicated UI thread for a top-level Explorer Lite window, reserves its
    /// initial placement synchronously on the coordinator thread, and records it in `self.threads`.
    pub(crate) fn spawn_window_thread(&mut self, ipc_hwnd: HWND) {
        let is_duplicate = !self.threads.is_empty();
        // 1. No windows open yet -> load saved registry placement (or center on primary monitor).
        let initial_placement = if !is_duplicate {
            plan_first_window_placement()
        }
        // 2. A window is still starting up (rapid back-to-back launches) -> cascade +1 step from
        //    the spot saved in `pending_anchor`.
        else if let Some((_, pending_rect)) = self.pending_anchor {
            plan_cascaded_placement_from_rect(pending_rect)
        }
        // 3. Windows are already open and finished starting (normal case) -> cascade +1 step from
        //    the last activated live window's real current position.
        else {
            let anchor_hwnd = self
                .threads
                .iter()
                .rev()
                .find(|entry| entry.hwnd_raw != 0)
                .map(|entry| HWND(entry.hwnd_raw as *mut _));
            plan_cascaded_placement_from_anchor(anchor_hwnd)
        };

        self.next_window_id = self.next_window_id.wrapping_add(1);
        let window_id = self.next_window_id;

        let ipc_hwnd_raw = ipc_hwnd.0 as usize;

        match thread::Builder::new()
            .name(format!("explorer-lite-window-{window_id}"))
            .spawn(move || {
                run_window_thread(ipc_hwnd_raw, window_id, is_duplicate, initial_placement);
            }) {
            Ok(handle) => {
                // Reserve this window's planned rect immediately so any subsequent launch that
                // arrives before this window shows cascades from it without overlapping.
                self.pending_anchor = Some((window_id, initial_placement.rect));
                self.threads.push(WindowEntry {
                    id: window_id,
                    hwnd_raw: 0,
                    handle,
                });
            }
            Err(err) => {
                log::error!("Failed to spawn window thread: {err}");
            }
        }
    }

    /// Records a window's HWND and moves it to the back of `self.threads` so it becomes the
    /// cascade anchor for subsequent launches.
    fn handle_window_activated(&mut self, window_id: usize, hwnd_raw: usize) {
        if let Some(pos) = self.threads.iter().position(|entry| entry.id == window_id) {
            let mut entry = self.threads.remove(pos);
            if entry.hwnd_raw == 0 {
                // # Why clear `pending_anchor` to `None`?
                // After Window 1 shows up, the user might drag it somewhere else. Clearing
                // `pending_anchor` makes the next launch read Window 1's real live position
                // instead of cascading from the old initial `rect_1`.
                //
                // # Why check `id == window_id` instead of clearing unconditionally?
                // Spawning is async. A possible real timeline looks like this:
                //   t =  0ms (coordinator thread): spawns Window 1 thread -> `pending_anchor = (1, rect_1)`
                //       inside `spawn_window_thread()` (returns immediately, doesn't wait for Window 1 to show)
                //   t =  5ms (coordinator thread): user clicks again, spawns Window 2 thread -> `pending_anchor`
                //       is immediately overwritten inside `spawn_window_thread()` with `(2, rect_2)` (still doesn't wait)
                //   t = 80ms (Window 1 thread): Window 1 finally finishes initializing `IExplorerBrowser` and
                //       `AddressBar`, calls `ShowWindow`, and sends `WM_APP_WINDOW_ACTIVATED(id = 1)`
                //   t = 80ms (coordinator thread): receives Window 1's notification, `pending_anchor` is already `(2, rect_2)`!
                //       If we cleared it unconditionally right here, Window 2's reserved spot `(2, rect_2)` would be lost.
                //       If Window 3 then launches before Window 2 shows, it falls back to Window 1's `rect_1`,
                //       calculates `rect_2`, and lands right on top of Window 2.
                //
                // In short: if `pending_anchor` is `Some` and `id != window_id`, a newer window was spawned
                // asynchronously after this one — keep it. Only clear once `id == window_id` matches
                // (the latest spawned window has finished showing).
                entry.hwnd_raw = hwnd_raw;
                if self.pending_anchor.is_some_and(|(id, _)| id == window_id) {
                    self.pending_anchor = None;
                }
            } else {
                // `entry.hwnd_raw != 0` means this window was already shown before, and this time
                // the user manually clicked back to it (or switched back with Alt+Tab).
                //
                // Example:
                // 1. You just launched twice: Window 1 is already on screen, and Window 2 is still
                //    starting up (`pending_anchor` still holds Window 2's spot).
                // 2. Before Window 2 pops up, you click Window 1 with your mouse to focus back on it.
                // 3. The code then:
                //    - `self.pending_anchor = None;` -> clears Window 2's spot;
                //    - `self.threads.push(entry);` -> moves Window 1 to the back of `self.threads`.
                // 4. Now if you open Window 3, it cascades +1 step from the real position of Window 1
                //    (the one you just clicked), instead of following Window 2 which hasn't popped up yet.
                self.pending_anchor = None;
            }
            self.threads.push(entry);
        }
    }

    /// Handles a `WM_APP_WINDOW_EXITED` message from a closing window thread.
    fn handle_window_exited(&mut self, ipc_hwnd: HWND, window_id: usize) {
        if self.pending_anchor.is_some_and(|(id, _)| id == window_id) {
            self.pending_anchor = None;
        }
        if let Some(pos) = self.threads.iter().position(|entry| entry.id == window_id) {
            let entry = self.threads.remove(pos);
            let _ = entry.handle.join();
        }

        // If the roster is now empty (the last open window just closed), tear down the hidden
        // IPC window and post `WM_QUIT` so `GetMessageW` in `run()` returns 0 and exits the process.
        if self.threads.is_empty() {
            unsafe {
                let _ = DestroyWindow(ipc_hwnd);
                PostQuitMessage(0);
            }
        }
    }

    pub(crate) fn join_all(&mut self) {
        for entry in self.threads.drain(..) {
            let _ = entry.handle.join();
        }
    }
}

/// Window procedure for the hidden IPC coordinator window (`HWND_MESSAGE`).
///
/// # Flow
///
/// ```text
/// │
/// ├── WM_CREATE (runs once during CreateWindowExW)
/// │    └── Pulls the previously passed CoordinatorState pointer from lpCreateParams
/// │        -> saves it in `GWLP_USERDATA` -> returns LRESULT(0)
/// │
/// ├── All later messages (load `state` from `GWLP_USERDATA`)
/// │    ├── WM_APP_NEW_WINDOW    -> spawns a new window thread (`spawn_window_thread`) -> returns LRESULT(0)
/// │    ├── WM_APP_WINDOW_EXITED -> removes & joins exited thread; quits process if last -> returns LRESULT(0)
/// │    ├── WM_NCDESTROY         -> clears `GWLP_USERDATA` back to 0 -> falls through to DefWindowProcW
/// │    └── anything else        -> falls through to DefWindowProcW
/// │
/// └── Fallback: `DefWindowProcW` handles standard system messages.
/// ```
unsafe extern "system" fn ipc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE
        && let Some(create_struct) = unsafe { (lparam.0 as *const CREATESTRUCTW).as_ref() }
    {
        let state_ptr = create_struct.lpCreateParams.cast::<CoordinatorState>();
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };
        return LRESULT(0);
    }

    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CoordinatorState };
    if let Some(state) = unsafe { state_ptr.as_mut() } {
        match msg {
            WM_APP_NEW_WINDOW => {
                state.spawn_window_thread(hwnd);
                return LRESULT(0);
            }
            WM_APP_WINDOW_ACTIVATED => {
                state.handle_window_activated(wparam.0, lparam.0 as usize);
                return LRESULT(0);
            }
            WM_APP_WINDOW_EXITED => {
                state.handle_window_exited(hwnd, wparam.0);
                return LRESULT(0);
            }
            WM_NCDESTROY => unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            },
            _ => {}
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Creates a hidden message-only window (`HWND_MESSAGE`) that receives cross-process
/// `WM_APP_NEW_WINDOW` requests and `WM_APP_WINDOW_EXITED` notices from window threads.
pub(crate) fn create_ipc_window(state: &mut CoordinatorState) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let hinstance = HINSTANCE(instance.0);

    let wnd_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(ipc_wnd_proc),
        hInstance: hinstance,
        lpszClassName: IPC_WINDOW_CLASS_NAME,
        ..Default::default()
    };

    unsafe {
        let _ = RegisterClassExW(&raw const wnd_class);
    }

    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            IPC_WINDOW_CLASS_NAME,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            // Passing `HWND_MESSAGE` as the parent creates a "message-only window":
            // - Invisible, no size, no taskbar entry, no Z-order, and no mouse/keyboard input.
            // - Cannot be hit by broadcast messages, yet still has a full message queue and can
            //   be located by duplicate launches via `FindWindowW(IPC_WINDOW_CLASS_NAME, None)`.
            // - Exists purely as a lightweight mailbox for `WM_APP_NEW_WINDOW` and `WM_APP_WINDOW_EXITED`.
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            // Because `ipc_wnd_proc` is a plain C callback (`extern "system"`), it cannot capture
            // `state` directly like a Rust closure. We pass its raw pointer here via `lpCreateParams`:
            //   CreateWindowExW -> WM_CREATE (extract & store in GWLP_USERDATA)
            //                   -> WM_APP_NEW_WINDOW / WM_APP_WINDOW_EXITED (read back & mutate state)
            //                   -> WM_NCDESTROY (clear GWLP_USERDATA back to 0)
            // Note: `state` is heap-pinned inside `Box` in `run()`, so its address stays valid for
            // the entire lifetime of this IPC window.
            Some((&raw mut *state).cast()),
        )
    }
}

/// Runs one window's dedicated UI thread (`"explorer-lite-window-{window_id}"`).
fn run_window_thread(
    ipc_hwnd_raw: usize,
    window_id: usize,
    is_duplicate: bool,
    initial_placement: InitialPlacement,
) {
    let result = (|| -> Result<()> {
        // Install thread-local DWM transition hook and whitelist this UI thread for dark mode hooks.
        let _thread_hooks = HookGuard::install_thread_msg_preprocess_hook()?;

        // Initialize OLE (and STA COM) on this window's dedicated UI thread.
        let _ole = OleGuard::new()?;

        // Create and run the window's own message pump.
        let controller =
            AppController::new(ipc_hwnd_raw, window_id, is_duplicate, initial_placement);
        let window = MainWindow::create(controller)?;
        let _exit_code = window.run_message_loop()?;
        Ok(())
    })();

    if let Err(err) = result {
        log::error!("Window thread {window_id} exited with error: {err:?}");
    }

    unsafe {
        let _ = PostMessageW(
            Some(HWND(ipc_hwnd_raw as *mut _)),
            WM_APP_WINDOW_EXITED,
            WPARAM(window_id),
            LPARAM(0),
        );
    }
}
