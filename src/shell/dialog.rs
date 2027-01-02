//! Embedded `IFileOpenDialog` used as the top address bar.

use crate::core::com::ComGuard;
use crate::core::hook::{HookGuard, enable_hide_libraries_for_current_thread};
use crate::ui::dpi::{BASE_DPI, window_dpi};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, FALSE, HANDLE, HWND, LPARAM, LRESULT, RECT, S_FALSE, TRUE, WAIT_EVENT,
    WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetWindowRgnBox, NULLREGION, RDW_ALLCHILDREN, RDW_ERASE,
    RDW_INVALIDATE, RedrawWindow, SetWindowRgn,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::Controls::{
    NMHDR, RBN_HEIGHTCHANGE, TB_GETBUTTON, TBBUTTON, TBSTATE_ENABLED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::Shell::{
    DefSubclassProc, FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FDEOR_DEFAULT,
    FDESVR_DEFAULT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileDialog,
    IFileDialogEvents, IFileDialogEvents_Impl, IFileOpenDialog, IShellItem, RemoveWindowSubclass,
    SICHINT_CANONICAL, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, DispatchMessageW, EndMenu, GW_CHILD, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE,
    GetClassNameW, GetClientRect, GetParent, GetWindow, GetWindowLongW, GetWindowRect, HWND_BOTTOM,
    HWND_TOP, IDC_ARROW, IDCANCEL, IDOK, IsWindowVisible, LoadCursorW, MSG, MoveWindow,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_ALLINPUT,
    STYLESTRUCT, SW_HIDE, SW_SHOWNOACTIVATE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetCursor, SetParent, SetWindowLongW,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOWPOS, WM_APP, WM_COMMAND, WM_ENABLE,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_NCDESTROY, WM_NOTIFY, WM_QUIT, WM_SETCURSOR,
    WM_SHOWWINDOW, WM_SIZE, WM_STYLECHANGING, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING,
    WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_WINDOWEDGE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{AgileReference, BOOL, Interface, Ref, Result, implement};

const SUBCLASS_ID: usize = 1;
const FROZEN_CHILD_SUBCLASS_ID: usize = 2;
const ADDRESS_BAND_SUBCLASS_ID: usize = 3;
const DISABLED_CHILD_SUBCLASS_ID: usize = 4;
const REBAR_SUBCLASS_ID: usize = 5;

// Undocumented internal command ID emitted by `ExplorerFrame`'s `Address Band Root` toolbar for the Refresh button.
const CMD_ADDRESS_BAR_REFRESH: u16 = 0x0066;

/// Custom message sent to the host window when the address bar needs a layout update.
pub const WM_APP_LAYOUT: u32 = WM_APP + 1;
/// Custom message sent to the host window when the user clicks the address bar refresh button.
pub const WM_APP_REFRESH: u32 = WM_APP + 4;
/// Custom message sent to the host window after the `IFileOpenDialog` STA thread exits `Show()`.
pub const WM_APP_DIALOG_CLOSED: u32 = WM_APP + 5;

const WM_APP_SET_FOLDER: u32 = WM_APP + 10;
const WM_APP_RESIZE: u32 = WM_APP + 11;
const WM_APP_CLOSE: u32 = WM_APP + 13;
const WM_APP_ISOLATE: u32 = WM_APP + 14;

const WM_APP_GO_BACK: u32 = WM_APP + 12;
const WM_APP_GO_FORWARD: u32 = WM_APP + 15;
const WM_APP_GO_UP: u32 = WM_APP + 16;

/// Wraps an embedded `IFileOpenDialog` running on a dedicated STA thread, clipped down to its top `ReBarWindow32`.
pub struct AddressBar {
    dlg_hwnd: Arc<AtomicUsize>,
    rebar_hwnd: Arc<AtomicUsize>,
    last_width: AtomicI32,
    ignore_next_folder_echo: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    pending_folder: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for AddressBar {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            // Request the embedded dialog to close and block until the STA thread
            // finishes cleaning up COM and exits cleanly, preventing orphan-thread crashes.
            let _ = self.close();
            let _ = handle.join();
        }
    }
}

impl AddressBar {
    /// Spawns a dedicated STA thread that creates, embeds, and runs `IFileOpenDialog::Show(None)`.
    pub fn new(
        host_hwnd: HWND,
        initial_folder: &IShellItem,
        on_folder_change: impl Fn(&IShellItem) + Send + Sync + 'static,
    ) -> Result<Self> {
        let host_hwnd_raw = host_hwnd.0 as usize;

        let initial_agile = AgileReference::new(initial_folder)?;
        let dlg_hwnd = Arc::new(AtomicUsize::new(0));
        let rebar_hwnd = Arc::new(AtomicUsize::new(0));
        let ignore_next_folder_echo = Arc::new(Mutex::new(None));
        let pending_folder = Arc::new(Mutex::new(None));
        let init_signal = Arc::new(InitSignal::new()?);

        let thread_dlg_hwnd = dlg_hwnd.clone();
        let thread_rebar_hwnd = rebar_hwnd.clone();
        let thread_ignore = ignore_next_folder_echo.clone();
        let thread_pending = pending_folder.clone();
        let thread_signal = init_signal.clone();

        let events = DialogEvents {
            host_hwnd: host_hwnd_raw,
            dlg_hwnd: thread_dlg_hwnd,
            rebar_hwnd: thread_rebar_hwnd,
            ignore_next_folder_echo: thread_ignore,
            pending_folder: thread_pending,
            on_folder_change: Box::new(on_folder_change),
        };

        let handle = std::thread::Builder::new()
            .name("address-bar-sta".into())
            .spawn(move || {
                run_dialog_sta_thread(&initial_agile, events, &thread_signal);
            })
            .map_err(|_| windows::core::Error::from(E_FAIL))?;

        // Block the main thread here until the STA thread finishes creating the dialog (or dies),
        // while pumping UI messages so cross-thread `SendMessage` calls won't deadlock `WM_CREATE`.
        let thread_handle = HANDLE(handle.as_raw_handle());
        wait_for_init(&init_signal, thread_handle)?;

        Ok(Self {
            dlg_hwnd,
            rebar_hwnd,
            last_width: AtomicI32::new(-1),
            ignore_next_folder_echo,
            pending_folder,
            thread: Some(handle),
        })
    }

    /// Updates the address bar folder to `target`, ignoring the single async echo it triggers.
    pub fn set_folder(&self, target: &IShellItem) -> Result<()> {
        let agile = AgileReference::new(target)?;
        *self
            .ignore_next_folder_echo
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(agile.clone());
        *self
            .pending_folder
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(agile);

        let dlg_hwnd = self.hwnd();
        if !dlg_hwnd.0.is_null() {
            let _ =
                unsafe { PostMessageW(Some(dlg_hwnd), WM_APP_SET_FOLDER, WPARAM(0), LPARAM(0)) };
        }
        Ok(())
    }

    /// Returns the embedded dialog `HWND` if attached.
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        HWND(self.dlg_hwnd.load(Ordering::Acquire) as *mut _)
    }

    /// Posts an asynchronous resize request to the embedded dialog thread when width changes.
    pub fn resize(&self, width: i32) {
        let hwnd = self.hwnd();
        // The top address bar's height doesn't change with the host window's height;
        // only check width to avoid redundant relayouts when stretching vertically.
        if !hwnd.0.is_null() && self.last_width.swap(width, Ordering::Relaxed) != width {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_RESIZE, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Returns the current physical height of the `ReBarWindow32` address bar.
    ///
    /// # Call Frequency
    /// Only invoked via `AppController::shell_browser_rect()` in three paths:
    /// 1. Every `WM_SIZE` (`on_size` -> `layout` -> `shell_browser_rect` -> `AddressBar::height`):
    ///    initial show, maximize/restore, and every frame while the user drag-resizes the window.
    /// 2. Every `WM_APP_LAYOUT` (`on_app_message` -> `layout` -> `shell_browser_rect` -> `AddressBar::height`):
    ///    - Once when the embedded dialog first finishes `SetParent` and attaches.
    ///    - Whenever `ReBarWindow32` reports `RBN_HEIGHTCHANGE` (e.g., DPI or toolbar layout change).
    /// 3. Once per system theme hot-switch rebuild (`on_theme_changed` -> `SetTimer(300ms)` ->
    ///    `on_timer` -> `rebuild_shell_browser_if_needed` -> `shell_browser_rect` -> `AddressBar::height`),
    ///    or via `flush_pending_browse` -> `rebuild_shell_browser_if_needed` if a navigation was in flight
    ///    when the timer fired.
    ///
    /// Although `height()` itself runs frequently (especially during drag-resizing), once
    /// `self.rebar_hwnd` is cached (by `SubclassState::setup_address_bar()` on the STA thread
    /// or the fallback branch below), every subsequent call is just an
    /// `AtomicUsize::load(Acquire)` plus a single `GetWindowRect` inside `measure_rebar_height()`.
    #[must_use]
    pub fn height(&self) -> i32 {
        let mut rebar = HWND(self.rebar_hwnd.load(Ordering::Acquire) as *mut _);
        // NOTE: Cross-thread startup race fallback ("whoever gets here first caches it"):
        // `OnFolderChange` stores `dlg_hwnd` first and then posts `WM_APP_LAYOUT` to the main
        // thread, while `rebar_hwnd` is written on the STA thread via:
        //   WM_WINDOWPOSCHANGED -> isolate_rebar_only() -> setup_address_bar() -> rebar_hwnd.store()
        //
        // Because both threads run concurrently, the STA thread may reach `setup_address_bar()`
        // either before or after the main thread handles `WM_APP_LAYOUT`:
        // - If the STA thread wins: `rebar_hwnd` is already cached; this branch is skipped.
        // - If the STA thread is slower: `dlg_hwnd` is already valid while `rebar_hwnd` is still 0.
        //   This branch finds `ReBarWindow32` itself and caches it so `height()` doesn't return 0
        //   (which would let `ShellBrowser` overlap the address bar).
        if rebar.0.is_null() {
            let dlg_hwnd = self.hwnd();
            if !dlg_hwnd.0.is_null()
                && let Some(found) = find_child_by_class(dlg_hwnd, "ReBarWindow32")
            {
                self.rebar_hwnd.store(found.0 as usize, Ordering::Release);
                rebar = found;
            }
        }

        measure_rebar_height(rebar)
    }

    /// Posts a request to trigger the native address bar Back toolbar button.
    pub fn go_back(&self) {
        self.post_nav_action(WM_APP_GO_BACK);
    }

    /// Posts a request to trigger the native address bar Forward toolbar button.
    pub fn go_forward(&self) {
        self.post_nav_action(WM_APP_GO_FORWARD);
    }

    /// Posts a request to trigger the native address bar Up toolbar button.
    pub fn go_up(&self) {
        self.post_nav_action(WM_APP_GO_UP);
    }

    fn post_nav_action(&self, msg: u32) {
        let dlg_hwnd = self.hwnd();
        if !dlg_hwnd.0.is_null() {
            let _ = unsafe { PostMessageW(Some(dlg_hwnd), msg, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Requests the embedded dialog to dismiss any active popup menu and close cleanly.
    pub fn close(&self) -> bool {
        let dlg_hwnd = self.hwnd();
        if !dlg_hwnd.0.is_null() {
            let _ = unsafe { PostMessageW(Some(dlg_hwnd), WM_APP_CLOSE, WPARAM(0), LPARAM(0)) };

            return true;
        }
        false
    }
}

struct OwnedEvent(HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

// SAFETY:
// `OwnedEvent` internally wraps a raw Win32 `HANDLE` (which is a raw pointer `*mut c_void`).
// By default, Rust marks any struct with raw pointers as `!Send` and `!Sync`.
//
// However, in Windows kernel architecture:
// 1. Event handles are thread-safe kernel synchronization primitives.
// 2. Any thread can safely signal the event (`SetEvent`) or wait on it (`WaitForMultipleObjects`).
// 3. Any thread can safely close the handle via `CloseHandle` upon drop.
// Therefore, manually asserting `Send` (safe to move to `"address-bar-sta"`) and `Sync`
// (safe to share across threads via `&InitSignal`) is 100% sound and safe.
unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

struct InitSignal {
    event: OwnedEvent,
    result: Mutex<Option<Result<()>>>,
}

impl InitSignal {
    fn new() -> Result<Self> {
        let handle = unsafe { CreateEventW(None, true, false, None)? };
        Ok(Self {
            event: OwnedEvent(handle),
            result: Mutex::new(None),
        })
    }

    fn complete(&self, res: Result<()>) {
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(res);
        let _ = unsafe { SetEvent(self.event.0) };
    }
}

/// Waits for the STA thread to finish setup, while keeping the UI message pump alive.
///
/// NOTE: Runs on the MAIN UI thread (not the STA thread).
///
/// # Why we replaced `mpsc::sync_channel` with `MsgWaitForMultipleObjects`
///
/// 1. `mpsc::recv()` only notices thread death if Rust runs `Drop` (normal panic). If an AV/EDR
///    force-kills the thread (`TerminateThread`), `Drop` never runs and `recv()` hangs forever.
/// 2. `IFileOpenDialog` is a massive Shell component that drags in IME (input methods), UI Automation,
///    and 3rd-party Shell extensions (7-Zip, cloud drives, etc.) during COM setup. Those modules
///    often send synchronous `SendMessage` queries (e.g., asking for fonts, DPI, or broadcasts)
///    to our main `host_hwnd`! If the main thread sleeps blindly inside `recv()`, it won't answer
///    those messages, causing both threads to deadlock inside `WM_CREATE`.
///
/// # How the Reentrant Message Pump Solves Deadlocks
///
/// Even though the main thread is currently paused inside `on_create()` (halfway through `wnd_proc`),
/// calling `DispatchMessageW` here safely triggers a **reentrant nested call** to `wnd_proc` on the
/// same stack. It handles the incoming query (usually falling through to `DefWindowProcW`), replies
/// to the waiting STA thread to unblock it, and cleanly unwinds back here to resume waiting!
///
/// # Flow
///
/// ```text
/// Listen to 3 signals simultaneously via `MsgWaitForMultipleObjects`:
/// handles = [0: signal.event (Green Light), 1: thread_handle (OS Thread Life)] + QS_ALLINPUT
/// │
/// ├── 0. `WAIT_OBJECT_0` (Green light turned on by `init_signal.complete()`)
/// │    └──> STA thread finished setup! Open `signal.result` drawer and return Ok / Err.
/// │
/// ├── 1. `WAIT_OBJECT_0 + 1` (Thread handle signaled by Windows Kernel)
/// │    └──> STA thread died prematurely (even if force-killed without Rust Drop)!
/// │         OS Kernel notifies us in 0ms -> bail out immediately with `Err(E_FAIL)`.
/// │
/// ├── 2. `WAIT_OBJECT_0 + handles.len()` (New UI message arrived in main thread's inbox)
/// │    └──> Drain all queued messages via non-blocking `PeekMessageW(..., PM_REMOVE)`:
/// │         ├── If `WM_QUIT` -> re-post `PostQuitMessage` with exit code & bail out (`E_FAIL`).
/// │         └── Otherwise -> `TranslateMessage` / `DispatchMessageW`
/// │             └──> Re-enters `wnd_proc` on the call stack, answers the query via `DefWindowProcW`,
/// │                  unblocks the sender, and unwinds back here to `continue` waiting!
/// │
/// └── 3. `WAIT_FAILED` / unexpected return
///      └──> API error or abnormal wait state -> bail out with thread error / `E_FAIL`.
/// ```
fn wait_for_init(signal: &InitSignal, thread_handle: HANDLE) -> Result<()> {
    let handles = [signal.event.0, thread_handle];
    let event_signaled = WAIT_OBJECT_0;
    let thread_terminated = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);
    let ui_message = WAIT_EVENT(WAIT_OBJECT_0.0 + handles.len() as u32);

    loop {
        let wait =
            unsafe { MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT) };
        if wait == event_signaled {
            return signal
                .result
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .unwrap_or_else(|| Err(E_FAIL.into()));
        }
        if wait == thread_terminated {
            return Err(E_FAIL.into());
        }
        if wait == ui_message {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if msg.message == WM_QUIT {
                    unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                    return Err(E_FAIL.into());
                }
                let _ = unsafe { TranslateMessage(&raw const msg) };
                unsafe { DispatchMessageW(&raw const msg) };
            }
            continue;
        }
        if wait == WAIT_FAILED {
            return Err(windows::core::Error::from_thread());
        }
        return Err(E_FAIL.into());
    }
}

fn run_dialog_sta_thread(
    initial_agile: &AgileReference<IShellItem>,
    events: DialogEvents,
    init_signal: &InitSignal,
) {
    let _com = match ComGuard::new() {
        Ok(guard) => guard,
        Err(err) => {
            init_signal.complete(Err(err));
            return;
        }
    };
    let _wnd_msg_preprocess_hook = HookGuard::install_thread_msg_preprocess_hook().ok();
    // Keep `IFileDialog::SetFolder` from redirecting folders like Pictures to `.library-ms`.
    enable_hide_libraries_for_current_thread();

    let host_hwnd_raw = events.host_hwnd;
    let setup = (|| -> Result<(IFileOpenDialog, u32)> {
        let initial_folder = initial_agile.resolve()?;
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)? };

        unsafe {
            dialog.SetOptions(FOS_PATHMUSTEXIST | FOS_PICKFOLDERS)?;
            dialog.SetFolder(&initial_folder)?;
        }

        let events: IFileDialogEvents = events.into();
        let cookie = unsafe { dialog.Advise(&events)? };

        Ok((dialog, cookie))
    })();

    let (dialog, cookie) = match setup {
        Ok(pair) => {
            init_signal.complete(Ok(()));

            pair
        }
        Err(err) => {
            init_signal.complete(Err(err));

            return;
        }
    };

    let _ = unsafe { dialog.Show(None) };

    if let Err(err) = unsafe { dialog.Unadvise(cookie) } {
        log::warn!("IFileDialog::Unadvise failed: {err:?}");
    }
    // Explicitly drop `dialog` BEFORE posting `WM_APP_DIALOG_CLOSED`, ensuring the child COM
    // dialog is fully released while the host parent window is still alive (prevents crashes/deadlocks).
    drop(dialog);

    let host_hwnd = HWND(host_hwnd_raw as *mut _);
    if !host_hwnd.0.is_null() {
        let _ =
            unsafe { PostMessageW(Some(host_hwnd), WM_APP_DIALOG_CLOSED, WPARAM(0), LPARAM(0)) };
    }
}

fn measure_rebar_height(rebar: HWND) -> i32 {
    if rebar.0.is_null() {
        return 0;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(rebar, &raw mut rect) }.is_ok() {
        let height = rect.bottom - rect.top;
        // Skip invalid heights (e.g. 0 or just a few pixels) when the control isn't ready yet.
        if height >= 20 {
            return height;
        }
    }
    0
}

/// Walks through all controls inside `parent` to find the first one whose class name
/// matches `target` (e.g. `"ReBarWindow32"`, ignoring upper/lower case).
///
/// # How the search works
///
/// ```text
/// │
/// ├── 1. Grab the first child of parent (GW_CHILD)
/// │    └──> No children inside? GW_CHILD gives HWND(0) -> while skips -> return None
/// │
/// ├── 2. Check if this child's class name matches target
/// │    ├──> Match! -> return Some(child) right away
/// │    └──> No match -> dig down into this child's own children (find_child_by_class(child, target))
/// │         ├──> Found inside -> pass Some(found) all the way back up
/// │         └──> Hit bottom with nothing found (returns None) -> move on to step 3
/// │
/// ├── 3. Jump to the next sibling at the same level (GW_HWNDNEXT) and repeat step 2
/// │
/// └── 4. All siblings checked (GW_HWNDNEXT gives HWND(0))
///      └──> while loop exits -> falls through to return None (completely done)
/// ```
///
/// NOTE: Compares each `u16` char directly with `target`'s ASCII bytes (`<= 0x7F` makes sure
/// non-ASCII chars don't falsely match) so we don't have to create a `String` for every control.
fn find_child_by_class(parent: HWND, target: &str) -> Option<HWND> {
    let mut child = unsafe { GetWindow(parent, GW_CHILD).unwrap_or_default() };
    while !child.0.is_null() {
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(child, &mut buf) };
        let class_name = &buf[..len as usize];
        if class_name.len() == target.len()
            && class_name
                .iter()
                .zip(target.bytes())
                .all(|(&class_name, target)| {
                    class_name <= 0x7F && (class_name as u8).eq_ignore_ascii_case(&target)
                })
        {
            return Some(child);
        }

        if let Some(found) = find_child_by_class(child, target) {
            return Some(found);
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT).unwrap_or_default() };
    }
    None
}

struct SubclassState {
    host_hwnd: HWND,
    dialog: IFileDialog,
    ignore_next_folder_echo: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    pending_folder: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    rebar_hwnd: Arc<AtomicUsize>,
    top_hwnd: HWND,
    address_band_subclassed: bool,
    rebar_subclassed: bool,
    last_rgn_height: i32,
    last_rgn_width: i32,
}

impl SubclassState {
    /// Locates, hooks, and caches the `ReBarWindow32` address bar inside `dlg_hwnd`.
    ///
    /// # The Nesting Layout
    ///
    /// Common File Dialog controls are deeply nested:
    ///
    /// ```text
    /// dlg_hwnd (Root Dialog Window)
    /// │
    /// ├── [top_hwnd] (Immediate child under dlg_hwnd) <── KEPT VISIBLE (Whitelisted)
    /// │     └── ...
    /// │           └── [rebar_hwnd] (ReBarWindow32) <── Actual address bar
    /// │                 └── Address Band Root (Toolbar containing the Refresh button)
    /// │
    /// ├── [Hidden Clutter] (ListView / file thumbnails) <── Forced SW_HIDE
    /// ├── [Hidden Clutter] (Search bar / navigation pane) <── Forced SW_HIDE
    /// └── [Hidden Clutter] (OK / Cancel / Help buttons)   <── Forced SW_HIDE
    /// ```
    ///
    /// # Execution Flow & The Two HWNDs
    ///
    /// ```text
    /// │
    /// ├── 1. Cache Check (if self.rebar_hwnd.0.is_null())
    /// │    ├── Hit: HWNDs already cached -> skips searching entirely -> instant 0ms return.
    /// │    └── Miss: First run -> proceeds to step 2 to do the heavy tree scan.
    /// │
    /// ├── 2. Locate rebar_hwnd:
    /// │    Searches the control tree for "ReBarWindow32". We need this handle directly
    /// │    to measure its real physical pixel height (measure_rebar_height) for clipping.
    /// │
    /// ├── 3. Trace top_hwnd:
    /// │    Walks up the parent chain until reaching the immediate child of dlg_hwnd.
    /// │    Later, isolate_rebar_only runs a loop to hide all direct children of dlg_hwnd.
    /// │    We save top_hwnd to serve as a whitelist check (if child != top), ensuring
    /// │    the loop skips the entire branch that contains our address bar.
    /// │
    /// ├── 4. Store Cache (self.rebar_hwnd = rebar; self.top_hwnd = top;):
    /// │    Dragging or resizing the host window bombards this procedure with dozens of
    /// │    WM_WINDOWPOSCHANGED messages per second. Writing these two fields saves the
    /// │    resolved handles in state permanently. This turns what would be an expensive,
    /// │    lag-inducing recursive search on every resize frame into a single pointer read.
    /// │
    /// ├── 5. Subclass Address Band:
    /// │    Hooks into "Address Band Root" to hijack the 0x0066 refresh button clicks.
    /// │
    /// └── 6. Subclass ReBar:
    ///      Hooks into "ReBarWindow32" to block drag-resizing between the address bar and search box.
    /// ```
    fn rebar_hwnd(&self) -> HWND {
        HWND(self.rebar_hwnd.load(Ordering::Acquire) as *mut _)
    }

    fn setup_address_bar(&mut self, dlg_hwnd: HWND) -> Option<(HWND, HWND)> {
        let mut rebar = self.rebar_hwnd();
        if self.top_hwnd.0.is_null() {
            if rebar.0.is_null() {
                rebar = find_child_by_class(dlg_hwnd, "ReBarWindow32")?;
                self.rebar_hwnd.store(rebar.0 as usize, Ordering::Release);
            }
            // Find the container right under dlg_hwnd that holds the rebar,
            // so we don't accidentally hide it along with the other controls.
            let mut top = rebar;
            while let Ok(parent) = unsafe { GetParent(top) } {
                if parent == dlg_hwnd || parent.0.is_null() {
                    break;
                }
                top = parent;
            }
            self.top_hwnd = top;
        }

        // Intercept Refresh button clicks (0x0066) and forward `WM_APP_REFRESH` to `host_hwnd`.
        if !self.address_band_subclassed
            && let Some(addr_band) = find_child_by_class(rebar, "Address Band Root")
            && unsafe {
                SetWindowSubclass(
                    addr_band,
                    Some(address_band_proc),
                    ADDRESS_BAND_SUBCLASS_ID,
                    self.host_hwnd.0 as usize,
                )
                .as_bool()
            }
        {
            self.address_band_subclassed = true;
        }

        // Block drag-resizing on the bare `ReBarWindow32` surface and keep the standard arrow cursor.
        if !self.rebar_subclassed
            && unsafe {
                SetWindowSubclass(rebar, Some(rebar_subclass_proc), REBAR_SUBCLASS_ID, 0).as_bool()
            }
        {
            self.rebar_subclassed = true;
        }

        Some((rebar, self.top_hwnd))
    }

    fn rebar_height(&mut self, dlg_hwnd: HWND) -> i32 {
        self.setup_address_bar(dlg_hwnd)
            .map_or(0, |(rebar, _)| measure_rebar_height(rebar))
    }
}

/// Clips `dlg_hwnd` down to its top `ReBarWindow32` address bar and hides/freezes all other controls.
///
/// # Call Sites
/// All callers run on the `"address-bar-sta"` thread inside `dlg_subclass_proc`:
/// 1. `WM_WINDOWPOSCHANGED` — dialog attach/show, any size/position/Z-order change, or when
///    the main window width changes:
///    `WM_SIZE -> layout() -> AddressBar::resize(width) -> WM_APP_RESIZE -> MoveWindow(0, 0, 0, 0) -> WM_WINDOWPOSCHANGED`.
/// 2. `WM_NOTIFY` (`RBN_HEIGHTCHANGE`) — when `ReBarWindow32` changes height (e.g., DPI or
///    toolbar layout changes).
/// 3. `WM_APP_SET_FOLDER` (`handle_set_folder`) — called directly in the `else` branch right
///    after `IFileDialog::SetFolder` succeeds.
/// 4. `WM_APP_ISOLATE` — deferred (to avoid reentrancy) from:
///    - `DialogEvents::OnFolderChange` (after switching folders, excluding the first attach), and
///    - `frozen_child_proc` (when the dialog tries to show one of the hidden extra controls again).
fn isolate_rebar_only(dlg_hwnd: HWND, state: &mut SubclassState) {
    // 1. Measure the address bar height and dialog outer width (clamped to >= 0).
    let bar_height = state.rebar_height(dlg_hwnd);
    let mut dlg_rc = RECT::default();
    let dlg_width = if unsafe { GetWindowRect(dlg_hwnd, &raw mut dlg_rc) }.is_ok() {
        (dlg_rc.right - dlg_rc.left).max(0)
    } else {
        0
    };

    // 2. Skip if either dimension isn't valid yet; otherwise recreate the clip region
    //    whenever height or width changes so only the top address bar stays visible.
    if bar_height > 0
        && dlg_width > 0
        && (bar_height != state.last_rgn_height || dlg_width != state.last_rgn_width)
    {
        state.last_rgn_height = bar_height;
        state.last_rgn_width = dlg_width;
        let rgn = unsafe { CreateRectRgn(0, 0, dlg_width, bar_height) };
        if !rgn.is_invalid() {
            // "After a successful call to SetWindowRgn, the system owns the region specified
            // by the region handle hRgn. ... In particular, do not delete this region handle."
            // only delete `rgn` manually if SetWindowRgn fails.
            // REF: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowrgn
            let ok = unsafe { SetWindowRgn(dlg_hwnd, Some(rgn), false) };
            if ok == 0 {
                let _ = unsafe { DeleteObject(rgn.into()) };
            }
        }
    }

    // 3. Get the direct child container `top` that holds `ReBarWindow32`
    //    (searches and saves it on the first call; returns the saved handle afterward).
    let Some((_, top)) = state.setup_address_bar(dlg_hwnd) else {
        return;
    };

    // 4. Push `top` to the top of the Z-order.
    // Guard against ghost flickering from sibling bars (e.g., "Organize / View" CommandBar):
    // Because the entire dialog is aggressively clipped via `SetWindowRgn` down to only the
    // height of the address bar (~30-40px), navigating folders triggers the internal Shell
    // Layout Manager to recalculate control positions under extreme vertical constraints.
    // In doing so, the system tries to squeeze in the CommandBar, unexpectedly shifting its Y
    // coordinate up to 0 and internally raising it with `HWND_TOP` to make its buttons visible.
    //
    // For a split frame, this causes the CommandBar to pop up and paint over our address bar.
    // We immediately force our address bar container (`top`) back to the absolute top of the
    // Z-order before hiding and clipping the sibling controls below, eliminating the visual glitch.
    let _ = unsafe {
        SetWindowPos(
            top,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };

    // 5. For every other direct child of `dlg_hwnd` (skipping `top`, which holds our address bar):
    //    hide it, shrink its paint area to 0x0, and attach `frozen_child_proc` to block it from
    //    coming back.
    let mut hid_any = false;
    let mut child = unsafe { GetWindow(dlg_hwnd, GW_CHILD).unwrap_or_default() };
    while !child.0.is_null() {
        if child != top {
            if unsafe { IsWindowVisible(child).as_bool() } {
                hid_any = true;
                unsafe {
                    let _ = ShowWindow(child, SW_HIDE);
                    let _ = EnableWindow(child, false);
                }
            }
            // Strip the child of its rendering surface by setting an empty (0x0) clip region.
            // Even if the internal dialog attempts to force-show the control for a split frame,
            // an empty region physically prevents it from painting a single pixel over our ReBar.
            //
            // Skip if this child's paint area is already 0x0 (`NULLREGION`), so we don't keep
            // creating and setting the same empty region on every call.
            let mut rgn_box = RECT::default();
            if unsafe { GetWindowRgnBox(child, &raw mut rgn_box) } != NULLREGION {
                let empty_rgn = unsafe { CreateRectRgn(0, 0, 0, 0) };
                if !empty_rgn.is_invalid()
                    && unsafe { SetWindowRgn(child, Some(empty_rgn), true) } == 0
                {
                    let _ = unsafe { DeleteObject(empty_rgn.into()) };
                }
            }
            // Subclass every unwanted control (file list, buttons, etc.) to freeze them.
            // Whenever the user changes folders, this blocks the system from waking them up,
            // resizing them, or showing them on screen behind our back.
            //
            // No need to check if already hooked: once a control is subclassed with the same
            // (hwnd, proc, uid), Windows automatically ignores all subsequent subclass attempts,
            // so spamming this call is completely safe.
            let _ = unsafe {
                SetWindowSubclass(child, Some(frozen_child_proc), FROZEN_CHILD_SUBCLASS_ID, 0)
            };
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT).unwrap_or_default() };
    }

    // 6. If step 5 just hid a sibling that was still visible, repaint the address bar (`top`)
    //    to clear any leftover visual glitch. Skip otherwise to avoid unnecessary redraws.
    if hid_any {
        let _ = unsafe {
            RedrawWindow(
                Some(top),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            )
        };
    }

    // 7. Recursively disable and subclass all controls outside `top` so Tab/Shift+Tab
    //    cannot move keyboard focus onto hidden dialog controls.
    disable_controls_outside(dlg_hwnd, top);
}

/// Recursively disables (`WS_DISABLED`) and subclasses every control outside `top`
/// (`ReBarWindow32` subtree) so they can never receive keyboard focus.
///
/// This prevents `Tab` and `Shift+Tab` keys from landing on hidden dialog controls,
/// while `disabled_child_proc` ensures the dialog cannot internally re-enable them.
fn disable_controls_outside(parent: HWND, top: HWND) {
    let mut child = unsafe { GetWindow(parent, GW_CHILD).unwrap_or_default() };
    while !child.0.is_null() {
        if child != top {
            if unsafe { IsWindowEnabled(child).as_bool() } {
                unsafe {
                    let _ = EnableWindow(child, false);
                    let _ = SetWindowSubclass(
                        child,
                        Some(disabled_child_proc),
                        DISABLED_CHILD_SUBCLASS_ID,
                        0,
                    );
                }
            }
            disable_controls_outside(child, top);
        }
        child = unsafe { GetWindow(child, GW_HWNDNEXT).unwrap_or_default() };
    }
}

// NOTE: `#[implement]` macro expansion triggers `clippy::inline_always` internally.
#[implement(IFileDialogEvents)]
struct DialogEvents {
    host_hwnd: usize,
    dlg_hwnd: Arc<AtomicUsize>,
    rebar_hwnd: Arc<AtomicUsize>,
    ignore_next_folder_echo: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    pending_folder: Arc<Mutex<Option<AgileReference<IShellItem>>>>,
    on_folder_change: Box<dyn Fn(&IShellItem) + Send + Sync>,
}

impl IFileDialogEvents_Impl for DialogEvents_Impl {
    fn OnFileOk(&self, _pfd: Ref<IFileDialog>) -> Result<()> {
        // Refuse OK (S_FALSE) so pressing Enter on a ReBar control can never accept & close the embedded dialog.
        Err(S_FALSE.into())
    }

    fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }

    fn OnFolderChange(&self, pfd: Ref<IFileDialog>) -> Result<()> {
        let dialog = pfd.ok().expect("OnFolderChange received null IFileDialog");

        // IFileDialogEvents has no "OnCreate" callback; the first OnFolderChange is the earliest
        // point where the dialog HWND exists but isn't shown yet. Grab it via IOleWindow, turn it
        // into a WS_CHILD, and stuff it into the host before it can flash on screen.
        let mut first_attach = false;
        if self.dlg_hwnd.load(Ordering::Acquire) == 0
            && let Ok(ole_win) = dialog.cast::<IOleWindow>()
            && let Ok(dlg_hwnd) = unsafe { ole_win.GetWindow() }
        {
            first_attach = true;
            self.dlg_hwnd.store(dlg_hwnd.0 as usize, Ordering::Release);
            attach_dialog_to_host(self, dialog, dlg_hwnd);
        }

        if !first_attach && let Ok(folder) = unsafe { dialog.GetFolder() } {
            // NOTE: DO NOT call `isolate_rebar_only` directly here! The system is in an unstable state
            // transition; mutating layouts synchronously causes reentrancy crashes.
            // We post `WM_APP_ISOLATE` to queue up the isolation pass at the very back of the line,
            // letting Windows finish its active work before we clean up the layout.
            let dlg_hwnd_raw = self.dlg_hwnd.load(Ordering::Acquire);
            if dlg_hwnd_raw != 0 {
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(dlg_hwnd_raw as *mut _)),
                        WM_APP_ISOLATE,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }
            // Swallow the echo `OnFolderChange` from our own `set_folder()` call
            // (see `AppController::drain_events` in `src/app/controller.rs` for the full echo-suppression flow).
            //
            // Why we MUST compare the exact folder instead of using a simple `bool` flag:
            // Because `SetFolder` runs asynchronously on this STA thread, a fast user might click
            // a different path (e.g. "C:\Windows") in the address bar before our pending `SetFolder("D:\Music")`
            // echo arrives. Comparing paths guarantees that a different folder is recognized as a
            // brand-new user navigation and NOT accidentally swallowed as an echo.
            let is_echo = self
                .ignore_next_folder_echo
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .and_then(|expected| expected.resolve().ok())
                .is_some_and(|expected| unsafe {
                    const ORDER_EQUAL: i32 = 0;
                    expected.Compare(&folder, SICHINT_CANONICAL.0 as u32) == Ok(ORDER_EQUAL)
                });
            if !is_echo {
                // Send AddressBarNavigated message.
                (self.on_folder_change)(&folder);
            }
        }
        Ok(())
    }

    fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }

    fn OnShareViolation(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        Ok(FDESVR_DEFAULT)
    }

    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }

    fn OnOverwrite(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> Result<FDE_OVERWRITE_RESPONSE> {
        Ok(FDEOR_DEFAULT)
    }
}

/// Converts the top-level `IFileOpenDialog` window into a child of `events.host_hwnd`.
fn attach_dialog_to_host(events: &DialogEvents_Impl, dialog: &IFileDialog, dlg_hwnd: HWND) {
    let host_hwnd = HWND(events.host_hwnd as *mut _);
    // 1. Hide from DWM while still top-level so an intermediate frame at (0, 0) never flashes.
    let cloaked = unsafe {
        DwmSetWindowAttribute(
            dlg_hwnd,
            DWMWA_CLOAK,
            std::ptr::from_ref(&TRUE).cast(),
            size_of::<BOOL>() as u32,
        )
    }
    .is_ok();

    let style = unsafe { GetWindowLongW(dlg_hwnd, GWL_STYLE) } as u32;
    // 2. Truly hide it (clear WS_VISIBLE) before uncloaking so step 3 won't flash.
    //    (Already hidden -> skip the redundant SetWindowLongW call.)
    if (style & WS_VISIBLE.0) != 0 {
        unsafe { SetWindowLongW(dlg_hwnd, GWL_STYLE, (style & !WS_VISIBLE.0) as i32) };
    }

    // 3. Uncloak NOW while still top-level.
    //    `DWMWA_CLOAK` only works on top-level windows: calling this after `SetParent`
    //    fails with `E_HANDLE` and leaves `DWM_CLOAKED_APP` stuck on Win11 (blocking mouse input).
    if cloaked {
        let _ = unsafe {
            DwmSetWindowAttribute(
                dlg_hwnd,
                DWMWA_CLOAK,
                std::ptr::from_ref(&FALSE).cast(),
                size_of::<BOOL>() as u32,
            )
        };
    }

    // 4. Strip top-level chrome and convert to a child window style.
    let new_style = (style
        & !(WS_POPUP.0
            | WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_SYSMENU.0
            | WS_VISIBLE.0))
        | WS_CHILD.0
        | WS_CLIPSIBLINGS.0;
    unsafe { SetWindowLongW(dlg_hwnd, GWL_STYLE, new_style as i32) };

    let ex_style = unsafe { GetWindowLongW(dlg_hwnd, GWL_EXSTYLE) } as u32;
    let new_ex_style =
        ex_style & !(WS_EX_DLGMODALFRAME.0 | WS_EX_WINDOWEDGE.0 | WS_EX_CLIENTEDGE.0);
    unsafe { SetWindowLongW(dlg_hwnd, GWL_EXSTYLE, new_ex_style as i32) };

    // Unlike MainWindow, there's no parent struct to tie this to!
    // So we're forced to use Box::into_raw to strip away Rust's auto-cleanup,
    // hand the raw pointer over to Windows, and clean it up ourselves in WM_NCDESTROY.
    let state = Box::into_raw(Box::new(SubclassState {
        host_hwnd,
        dialog: dialog.clone(),
        ignore_next_folder_echo: events.ignore_next_folder_echo.clone(),
        pending_folder: events.pending_folder.clone(),
        rebar_hwnd: events.rebar_hwnd.clone(),
        top_hwnd: HWND::default(),
        address_band_subclassed: false,
        rebar_subclassed: false,
        last_rgn_height: -1,
        last_rgn_width: -1,
    }));
    if !unsafe {
        SetWindowSubclass(
            dlg_hwnd,
            Some(dlg_subclass_proc),
            SUBCLASS_ID,
            state as usize,
        )
        .as_bool()
    } {
        // Reclaim state if subclass registration failed.
        unsafe { drop(Box::from_raw(state)) };
    }
    if let Err(err) = unsafe { SetParent(dlg_hwnd, Some(host_hwnd)) } {
        log::error!("IFileDialog::SetParent failed: {err:?}");
    } else {
        // Reveal only after reparenting into the still-hidden host window so the
        // dialog never flashes as a borderless top-level window at (0, 0).
        // Use SW_SHOWNOACTIVATE instead of SW_SHOW so it doesn't steal focus
        // before the main window is actually revealed.
        unsafe {
            let _ = ShowWindow(dlg_hwnd, SW_SHOWNOACTIVATE);
        }
    }
    // Flush any `set_folder()` call that happened before `dlg_hwnd` existed
    // (e.g., `ShellBrowser` navigated right after `AddressBar::new()` returned while
    // the STA thread was still starting up, so `PostMessageW` was skipped).
    if events
        .pending_folder
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
    {
        let _ = unsafe { PostMessageW(Some(dlg_hwnd), WM_APP_SET_FOLDER, WPARAM(0), LPARAM(0)) };
    }
    let _ = unsafe { PostMessageW(Some(host_hwnd), WM_APP_LAYOUT, WPARAM(0), LPARAM(0)) };
}

/// Blocks `ExplorerFrame`'s custom drag-resize handler between the address bar and search box.
///
/// All bands already carry `RBBS_NOGRIPPER | RBBS_HIDETITLE`, so `RB_BEGINDRAG` / band styles do
/// nothing here. Instead, the `SeparatorBand` gap is only 1px tall, so clicks fall straight onto
/// the bare `ReBarWindow32` surface where `ExplorerFrame` handles drag-resizing manually.
unsafe extern "system" fn rebar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    match msg {
        // Safe to swallow on the bare ReBar: all buttons, dropdowns, and edit boxes are child
        // windows that receive their own mouse messages directly.
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => return LRESULT(0),
        // Only override the cursor when hovering directly over `ReBarWindow32` itself,
        // leaving child controls (e.g., I-beam over address/search edits) untouched.
        WM_SETCURSOR if wparam.0 == hwnd.0 as usize => {
            if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_ARROW) } {
                unsafe { SetCursor(Some(cursor)) };
            }
            return LRESULT(1);
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(rebar_subclass_proc), uid_subclass);
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn address_band_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    dw_ref_data: usize,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let cmd_id = (wparam.0) as u16;
            let notify = (wparam.0 >> 16) as u16;
            if cmd_id == CMD_ADDRESS_BAR_REFRESH && notify == BN_CLICKED as u16 {
                let host_hwnd = HWND(dw_ref_data as *mut _);
                if !host_hwnd.0.is_null() {
                    let _ = unsafe {
                        PostMessageW(Some(host_hwnd), WM_APP_REFRESH, WPARAM(0), LPARAM(0))
                    };
                }
                // Consume the command so the hidden internal dialog view doesn't do redundant work.
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(address_band_proc), uid_subclass);
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn disabled_child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    match msg {
        // `IFileOpenDialog` internally tries to re-enable hidden controls (such as Open/Cancel
        // buttons, filename inputs) via `EnableWindow(..., TRUE)` whenever folders change or
        // user interaction occurs.
        //
        // In `WM_ENABLE`:
        // - `wparam != 0`: The window is being enabled.
        // - `wparam == 0`: The window is being disabled.
        //
        // # Why `if wparam.0 != 0` is required:
        // 1. One-way suppression: We only intercept attempts to enable the control, immediately
        //    forcing it back to disabled and consuming the message.
        // 2. Recursion guard: Calling `EnableWindow(hwnd, false)` synchronously emits another
        //    `WM_ENABLE` with `wparam == 0`. Filtering out `wparam == 0` breaks the feedback loop
        //    and prevents an immediate stack overflow crash.
        WM_ENABLE if wparam.0 != 0 => {
            let _ = unsafe { EnableWindow(hwnd, false) };
            return LRESULT(0);
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(disabled_child_proc), uid_subclass);
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn frozen_child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    match msg {
        // First line of defense: `IFileOpenDialog` doesn't know we hid everything below the
        // address bar. By default, when switching folders, it still tries to show, move, or
        // resize its own controls (file list, command bar, bottom buttons, etc.) as if it were
        // a normal full file dialog. Intercept `WM_WINDOWPOSCHANGING` to stop that right here:
        // - If `SWP_SHOWWINDOW` is set: post `WM_APP_ISOLATE` to `dlg_hwnd` (queued to run
        //   afterward so we don't mutate layout mid-message) to sweep all extra controls again.
        // - Always strip `SWP_SHOWWINDOW` and force `SWP_NOSIZE | SWP_NOMOVE | SWP_HIDEWINDOW`
        //   so this control stays hidden and frozen.
        WM_WINDOWPOSCHANGING => {
            if let Some(wp) = unsafe { (lparam.0 as *mut WINDOWPOS).as_mut() } {
                if (wp.flags.0 & SWP_SHOWWINDOW.0) != 0
                    && let Ok(parent) = unsafe { GetParent(hwnd) }
                {
                    let _ =
                        unsafe { PostMessageW(Some(parent), WM_APP_ISOLATE, WPARAM(0), LPARAM(0)) };
                }
                wp.flags = (wp.flags & !SWP_SHOWWINDOW) | SWP_NOSIZE | SWP_NOMOVE | SWP_HIDEWINDOW;
                return LRESULT(0);
            }
        }
        // Second line of defense: catch direct `ShowWindow(hwnd, SW_SHOW)` calls.
        // For example, when you navigate to an inaccessible, missing, or broken folder,
        // `IFileOpenDialog` may report an error and directly call `ShowWindow(child, SW_SHOW)`
        // to pop a hidden prompt or button back onto the screen, bypassing `WM_WINDOWPOSCHANGING`.
        // - `wparam != 0`: being shown -> hide it right back with `SW_HIDE` and swallow the message.
        // - `wparam == 0`: being hidden (including our own `SW_HIDE`) -> ignore, avoiding recursion.
        WM_SHOWWINDOW if wparam.0 != 0 => {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            return LRESULT(0);
        }
        // Third line of defense: block any unexpected attempt to turn `WS_VISIBLE` back on
        // via `SetWindowLongW(..., GWL_STYLE, ...)` (rare, just a safety net alongside the two above).
        // - `wparam == GWL_STYLE`: regular window style flags are being changed.
        // - `ss.styleNew &= !WS_VISIBLE.0`: clear `WS_VISIBLE` before it takes effect,
        //   while letting other style changes pass through normally.
        WM_STYLECHANGING if wparam.0 as i32 == GWL_STYLE.0 => {
            if let Some(ss) = unsafe { (lparam.0 as *mut STYLESTRUCT).as_mut() } {
                ss.styleNew &= !WS_VISIBLE.0;
            }
        }
        WM_SIZE => return LRESULT(0),
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(frozen_child_proc), uid_subclass);
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Emulates clicking a button inside a native address bar `ReBarWindow32` band toolbar
/// (e.g. `TravelBand` index 0 = Back, index 1 = Forward; `UpBand` index 0 = Up).
fn click_toolbar_button(state: &SubclassState, band_class: &str, index: usize) {
    // ```text
    // ├── 1. Locate Target Controls
    // │    └──> {band_class} -> ToolbarWindow32
    // │
    // ├── 2. Clone Button Metadata via Synchronous Out-Parameter
    // │    └──> SendMessageW(TB_GETBUTTON, index, &raw mut btn)
    // │         The toolbar copies its internal state (`fsState`) and undocumented
    // │         command ID (`idCommand`) into our buffer.
    // │
    // ├── 3. Enabled Check (Skip when grayed out)
    // │    └──> Check `(btn.fsState & TBSTATE_ENABLED) != 0`
    // │         Only proceed if the target button is actively clickable.
    // │
    // └── 4. Forge and Dispatch Native Command
    //      └──> Win32 controls report user interactions to their parent via `WM_COMMAND`.
    //           We query `GetParent(toolbar)` and post a matching `WM_COMMAND`:
    //           - WPARAM: stolen `btn.idCommand`
    //           - LPARAM: `toolbar` HWND
    //           The parent receives this and executes the native navigation action!
    // ```
    let rebar = state.rebar_hwnd();
    if !rebar.0.is_null()
        && let Some(band) = find_child_by_class(rebar, band_class)
        && let Some(toolbar) = find_child_by_class(band, "ToolbarWindow32")
    {
        let mut tbbtn = TBBUTTON::default();
        let ok = unsafe {
            SendMessageW(
                toolbar,
                TB_GETBUTTON,
                Some(WPARAM(index)),
                Some(LPARAM((&raw mut tbbtn) as isize)),
            )
        };
        if ok.0 != 0
            && (tbbtn.fsState & TBSTATE_ENABLED as u8) != 0
            && let Ok(parent) = unsafe { GetParent(toolbar) }
        {
            let _ = unsafe {
                PostMessageW(
                    Some(parent),
                    WM_COMMAND,
                    WPARAM(tbbtn.idCommand as usize),
                    LPARAM(toolbar.0 as isize),
                )
            };
        }
    }
}

/// Syncs the top address bar to the new folder opened in the main thread's file view (`IExplorerBrowser`).
///
/// # Why this helper function exists
/// The address bar is an embedded `IFileOpenDialog` living on its own STA thread (`"address-bar-sta"`),
/// so the main thread cannot call `SetFolder()` on it directly. Instead, the main thread drops the target
/// folder into `pending_folder` and posts `WM_APP_SET_FOLDER` to wake this thread up and run it here.
///
/// # Why call `isolate_rebar_only()` right after `SetFolder()`
/// Under the hood, `IFileOpenDialog` is still a full "Open File" dialog — we just forced everything
/// below the top address bar to stay hidden. Calling `SetFolder()` doesn't know about that: it thinks
/// it's a normal dialog and may re-layout, re-show, or re-enable its hidden parts (command bar, file
/// list, OK/Cancel buttons). Calling `isolate_rebar_only()` right after re-clips, re-hides, and
/// re-disables everything except the top address bar so nothing pops back up or steals focus.
///
/// ```text
/// handle_set_folder(hwnd, state)
/// │
/// ├── 1. Grab & resolve `pending_folder` sent from the main thread
/// │    └── Empty / resolve failed -> do nothing and return
/// │
/// └── 2. Call `state.dialog.SetFolder(&folder)` to update the address bar
///      ├── Err -> clear `ignore_next_folder_echo = None` (since `OnFolderChange` won't fire on
///      │          failure, leaving it set would wrongly swallow the user's next jump to this
///      │          same folder) and log a warning
///      └── Ok  -> call `isolate_rebar_only()` to hide/clip/disable extra controls again
/// ```
fn handle_set_folder(hwnd: HWND, state: &mut SubclassState) {
    let pending = state
        .pending_folder
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(agile) = pending
        && let Ok(folder) = agile.resolve()
    {
        if let Err(err) = unsafe { state.dialog.SetFolder(&folder) } {
            *state
                .ignore_next_folder_echo
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            log::warn!("IFileDialog::SetFolder failed: {err:?}");
        } else {
            isolate_rebar_only(hwnd, state);
        }
    }
}

unsafe extern "system" fn dlg_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid_subclass: usize,
    dw_ref_data: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            if let Some(wp) = unsafe { (lparam.0 as *mut WINDOWPOS).as_mut() }
                && let Ok(host_hwnd) = unsafe { GetParent(hwnd) }
            {
                let mut rect = RECT::default();
                if unsafe { GetClientRect(host_hwnd, &raw mut rect) }.is_ok() {
                    wp.x = 0;
                    wp.y = 0;
                    wp.cx = rect.right - rect.left;
                    // Intentionally give it a full 500 logical pixels of height to coax the system dialog
                    // into laying out the top ReBar address bar properly; the extra bottom half gets
                    // clipped away in WM_WINDOWPOSCHANGED with SetWindowRgn.
                    wp.cy = 500 * window_dpi(host_hwnd) / BASE_DPI;
                    // Push it to the very bottom of the host's child controls so it doesn't cover the host's own UI.
                    wp.hwndInsertAfter = HWND_BOTTOM;
                    // Clear the no-move / no-size / no-zorder flags so we take over everything—
                    // even on SW_SHOW or when the dialog tries to move around on its own.
                    wp.flags &= !(SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
                }
            }
            // -> WM_WINDOWPOSCHANGED
        }
        WM_WINDOWPOSCHANGED => {
            let res = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                isolate_rebar_only(hwnd, state);
            }
            return res;
        }
        WM_NOTIFY => {
            if let Some(nmhdr) = unsafe { (lparam.0 as *const NMHDR).as_ref() }
                && nmhdr.code == RBN_HEIGHTCHANGE
                && let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() }
            {
                isolate_rebar_only(hwnd, state);
                unsafe {
                    let _ =
                        PostMessageW(Some(state.host_hwnd), WM_APP_LAYOUT, WPARAM(0), LPARAM(0));
                }
            }
        }
        WM_COMMAND => {
            let cmd_id = (wparam.0) as u16;
            let notify = (wparam.0 >> 16) as u16;
            if cmd_id == IDOK.0 as u16 && notify == BN_CLICKED as u16 {
                // Swallow accidental default-button (IDOK) activation from Tab + Enter in the address bar.
                return LRESULT(0);
            }
        }
        WM_APP_RESIZE => {
            // Passing 0 for width and height triggers WM_WINDOWPOSCHANGING on the dialog's own STA thread;
            // the actual size is overwritten in WM_WINDOWPOSCHANGING above.
            let _ = unsafe { MoveWindow(hwnd, 0, 0, 0, 0, false) };
            return LRESULT(0);
        }
        WM_APP_SET_FOLDER => {
            // NOTE: `dlg_hwnd` was created on the `"address-bar-sta"` thread, so Windows always
            // invokes this `dlg_subclass_proc` on that exact same STA thread!
            //
            // # Why `pending_folder` & `ignore_next_folder_echo` exist
            //
            // `PostMessageW` can only carry raw integers (`WPARAM`/`LPARAM`), NOT COM pointers.
            // So the main thread drops the folder into `pending_folder` and rings `WM_APP_SET_FOLDER`
            // as a doorbell for this STA thread to pick it up.
            //
            // ```text
            // Route A: Success (e.g., user double-clicked "D:\Music" in ShellBrowser)
            // │
            // ├── 1. [Main Thread] AddressBar::set_folder()
            // │    ├──> Sets `ignore_next_folder_echo = D:\Music` (anti-loop silencer)
            // │    ├──> Sets `pending_folder = D:\Music`     (cross-thread dropbox)
            // │    └──> Posts WM_APP_SET_FOLDER to `dlg_hwnd`
            // │
            // ├── 2. [STA Thread] dlg_subclass_proc (RIGHT HERE!)
            // │    ├──> Picks up & clears `pending_folder` via `.take()`
            // │    └──> Safely calls `state.dialog.SetFolder(&folder)` on this STA thread
            // │
            // └── 3. [STA Thread] DialogEvents::OnFolderChange() fires automatically (echo!)
            //      └──> Checks `ignore_next_folder_echo` -> matches D:\Music -> `.take()` clears & swallows it!
            //           (Never sent back to Main Thread, preventing an infinite ping-pong loop)
            //
            // Route B: Failure (e.g., folder was deleted / inaccessible)
            // │
            // ├── 2. [STA Thread] `state.dialog.SetFolder(&folder)` returns Err (RIGHT HERE!)
            // │
            // └── 3. Emergency Cleanup:
            //      └──> `OnFolderChange` will NEVER fire for a failed jump!
            //           We MUST clear `ignore_next_folder_echo = None` right here, otherwise the token
            //           lingers forever and falsely swallows the user's future navigation to D:\Music.
            // ```
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                handle_set_folder(hwnd, state);
            }
            return LRESULT(0);
        }
        // Handles deferred isolation passes triggered by COM notifications (`OnFolderChange`)
        // or child subclass events (`WM_WINDOWPOSCHANGING`).
        //
        // WHY POST ASYNCHRONOUSLY INSTEAD OF CALLING DIRECTLY? (THE REENTRANCY TRAP)
        // In plain English: Windows runs this dialog on a single thread. When it sends us a
        // notification like `OnFolderChange`, the system is in the middle of executing a built-in
        // sequence of internal control operations (loading the view, laying out elements).
        //
        // If we directly modify controls (hiding them, resizing them, stripping regions) right inside
        // this notification callback, Windows mistakenly thinks the layout was refreshed mid-flight.
        // It immediately kicks off that same internal layout sequence a second time on the exact
        // same call stack before the first one ever finished!
        // Two layout passes colliding on the same thread corrupts internal pointers and causes
        // instant crashes (0xC0000005) or deadlocks.
        //
        // Raymond Chen (Microsoft) summarizes this exact pitfall:
        //   "And (generally speaking) it’s bad form to perform an operation that changes a system’s
        //    state while it’s notifying you that that very state change is in progress. When the state
        //    change is in progress, the state is unstable."
        //   REF: https://devblogs.microsoft.com/oldnewthing/20090420-00/?p=18523/
        //
        // Posting `WM_APP_ISOLATE` puts our isolation cleanup at the very end of the message line,
        // letting Windows completely finish its built-in operations before we sweep the floor.
        WM_APP_ISOLATE => {
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                isolate_rebar_only(hwnd, state);
            }
            return LRESULT(0);
        }
        WM_APP_GO_BACK => {
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                click_toolbar_button(state, "TravelBand", 0);
            }
            return LRESULT(0);
        }
        WM_APP_GO_FORWARD => {
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                click_toolbar_button(state, "TravelBand", 1);
            }
            return LRESULT(0);
        }
        WM_APP_GO_UP => {
            if let Some(state) = unsafe { (dw_ref_data as *mut SubclassState).as_mut() } {
                click_toolbar_button(state, "UpBand", 0);
            }
            return LRESULT(0);
        }
        WM_APP_CLOSE => {
            // Dismiss any active popup menu (e.g., navigation history dropdown) on this STA thread
            // so `IFileOpenDialog::Show()` isn't stuck inside a nested `TrackPopupMenu` loop after
            // `IDCANCEL` tears down the dialog window.
            unsafe {
                let _ = EndMenu();
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_COMMAND,
                    WPARAM(IDCANCEL.0 as usize),
                    LPARAM(0),
                );
            }

            return LRESULT(0);
        }
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(dlg_subclass_proc), uid_subclass);
            if dw_ref_data != 0 {
                drop(Box::from_raw(dw_ref_data as *mut SubclassState));
            }
        },
        _ => {}
    }

    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
