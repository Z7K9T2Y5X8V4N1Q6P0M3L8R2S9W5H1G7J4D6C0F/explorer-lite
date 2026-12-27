//! "Native" file manager for Windows.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod core;
pub mod shell;
pub mod ui;

use crate::core::com::OleGuard;
use crate::core::hook::HookGuard;
use crate::core::input::Modifiers;
use crate::core::theme;
use crate::shell::appearance::WindowAppearance;
use crate::shell::browser::{ShellBrowser, ViewNavAction, default_launch_folder};
use crate::shell::dialog::{AddressBar, WM_APP_DIALOG_CLOSED, WM_APP_LAYOUT, WM_APP_REFRESH};
use crate::shell::sound::play_navigation_sound;
use crate::ui::placement::{
    InitialPlacement, apply_window_placement, plan_cascaded_placement_from_anchor,
    plan_cascaded_placement_from_rect, plan_first_window_placement, save_window_placement,
};
use crate::ui::window::{MainWindow, WindowHandler};
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BUSY, FALSE, GetLastError, HANDLE, HINSTANCE, HWND,
    LPARAM, LRESULT, RECT, TRUE, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F5, VK_W};
use windows::Win32::UI::Shell::{IShellItem, SICHINT_CANONICAL};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, FindWindowW, GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MSG, PostMessageW, PostQuitMessage,
    RegisterClassExW, SHOW_WINDOW_CMD, SW_HIDE, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_CREATE, WM_KEYDOWN,
    WM_NCDESTROY, WNDCLASSEXW,
};
use windows::core::{AgileReference, BOOL, PCWSTR, Result, w};

const WM_APP_EVENT: u32 = WM_APP + 3;
const WM_APP_NEW_WINDOW: u32 = WM_APP + 100;
const WM_APP_WINDOW_EXITED: u32 = WM_APP + 101;
const WM_APP_WINDOW_ACTIVATED: u32 = WM_APP + 102;

const SINGLE_INSTANCE_MUTEX: PCWSTR =
    w!("Local\\ExplorerLite.SingleInstance.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");
const IPC_READY_EVENT: PCWSTR =
    w!("Local\\ExplorerLite.IpcReady.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");
const IPC_WINDOW_CLASS_NAME: PCWSTR =
    w!("ExplorerLiteIpcWClass.Z7K9T2Y5X8V4N1Q6P0M3L8R2S9W5H1G7J4D6C0F");
const IPC_READY_TIMEOUT_MS: u32 = 3000;

const NAV_KEY_COOLDOWN: Duration = Duration::from_millis(180);

const THEME_REBUILD_TIMER_ID: usize = 1;
const THEME_REBUILD_DELAY_MS: u32 = 300;

/// High-level UI events routed to `AppController`.
enum AppEvent {
    AddressBarNavigated(AgileReference<IShellItem>),
    ShellBrowserNavigated(AgileReference<IShellItem>),
    ShellBrowserNavigationFailed,
}

/// Lightweight thread-safe event queue that wakes the host window via `PostMessageW`.
#[derive(Clone)]
struct EventQueue {
    hwnd: usize,
    queue: Arc<Mutex<VecDeque<AppEvent>>>,
}

impl EventQueue {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd.0 as usize,
            queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn push(&self, event: AppEvent) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_APP_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    fn pop(&self) -> Option<AppEvent> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

#[derive(Default, PartialEq, Eq)]
enum WindowState {
    #[default]
    Hidden,
    Shown,
    Closing,
}

/// Main application controller holding window and shell state.
pub struct AppController {
    shell_browser: Option<ShellBrowser>,
    address_bar: Option<AddressBar>,
    events: Option<EventQueue>,
    current_folder: Option<IShellItem>,
    pending_browse: Option<IShellItem>,
    ignore_next_browse_echo: Option<IShellItem>,
    nav_cooldown_timer: Cell<Option<Instant>>,
    appearance: WindowAppearance,
    shell_browser_dark_mode: bool,
    pending_theme_rebuild: bool,
    window_state: WindowState,
    ipc_hwnd_raw: usize,
    window_id: usize,
    is_duplicate: bool,
    initial_placement: InitialPlacement,
}

impl AppController {
    fn new(
        ipc_hwnd_raw: usize,
        window_id: usize,
        is_duplicate: bool,
        initial_placement: InitialPlacement,
    ) -> Self {
        Self {
            shell_browser: None,
            address_bar: None,
            events: None,
            current_folder: None,
            pending_browse: None,
            ignore_next_browse_echo: None,
            nav_cooldown_timer: Cell::new(None),
            appearance: WindowAppearance::default(),
            shell_browser_dark_mode: false,
            pending_theme_rebuild: false,
            window_state: WindowState::default(),
            ipc_hwnd_raw,
            window_id,
            is_duplicate,
            initial_placement,
        }
    }

    fn shell_browser_rect(&self, width: i32, height: i32) -> RECT {
        let address_bar_height = self.address_bar.as_ref().map_or(0, AddressBar::height);
        RECT {
            left: 0,
            top: address_bar_height,
            right: width,
            // Clamp bottom to at least address_bar_height. If the window is shrunk smaller than the
            // address bar, bottom < top would yield a negative height (height <= 0), causing the
            // native IExplorerBrowser view to glitch out or crash inside layout calculations.
            bottom: height.max(address_bar_height),
        }
    }

    fn create_shell_browser(hwnd: HWND, rect: &RECT, events: &EventQueue) -> Result<ShellBrowser> {
        let shell_browser_events = events.clone();
        let shell_browser_failed_events = events.clone();
        ShellBrowser::new(
            hwnd,
            rect,
            move |item| {
                if let Ok(agile) = AgileReference::new(item).inspect_err(|err| {
                    log::warn!("Failed to create AgileReference for ShellBrowser item: {err:?}");
                }) {
                    shell_browser_events.push(AppEvent::ShellBrowserNavigated(agile));
                }
            },
            move || {
                shell_browser_failed_events.push(AppEvent::ShellBrowserNavigationFailed);
            },
        )
    }

    fn layout(&self, width: i32, height: i32) {
        if let Some(address_bar) = self.address_bar.as_ref() {
            address_bar.resize(width);
        }

        if let Some(shell_browser) = self.shell_browser.as_ref() {
            let rect = self.shell_browser_rect(width, height);
            if let Err(err) = shell_browser.set_rect(&rect) {
                log::warn!("IExplorerBrowser::SetRect failed: {err:?}");
            }
        }
    }

    fn is_same_shell_item(a: &IShellItem, b: &IShellItem) -> bool {
        const ORDER_EQUAL: i32 = 0;
        unsafe { a.Compare(b, SICHINT_CANONICAL.0 as u32) == Ok(ORDER_EQUAL) }
    }

    fn is_current_folder(&self, item: &IShellItem) -> bool {
        self.current_folder
            .as_ref()
            .is_some_and(|current_folder| Self::is_same_shell_item(current_folder, item))
    }

    fn browse_or_defer(&mut self, hwnd: HWND, folder: IShellItem) {
        let Some(shell_browser) = self.shell_browser.as_ref() else {
            return;
        };
        if shell_browser.is_navigating() {
            self.pending_browse = Some(folder);
            return;
        }
        // Trigger OnNavigationComplete event.
        if let Err(err) = shell_browser.browse_to_item(&folder) {
            if err.code() == ERROR_BUSY.to_hresult() {
                log::debug!("IExplorerBrowser::BrowseToObject busy, deferring navigation");
                self.pending_browse = Some(folder);
            } else {
                log::warn!("IExplorerBrowser::BrowseToObject failed: {err:?}");
            }
        } else {
            self.ignore_next_browse_echo = Some(folder.clone());
            self.current_folder = Some(folder.clone());
            self.appearance.update(hwnd, &folder);
            play_navigation_sound();
        }
    }

    fn flush_pending_browse(&mut self, hwnd: HWND) {
        let is_navigating = self
            .shell_browser
            .as_ref()
            .is_some_and(ShellBrowser::is_navigating);
        // # Guard against mid-flight reentrancy
        //
        // If an AddressBar jump or rapid user clicks arrive while the browser is still loading
        // an earlier folder, `is_navigating` will legitimately be true.
        //
        // Returning here is completely safe and NEVER drops pending work:
        // Even if 1000 rapid jump requests arrive mid-flight, they simply overwrite/coalesce into
        // the single latest target in `pending_browse`. Crucially, because `pending_browse.take()`
        // sits strictly downstream of this check, it hasn't been consumed yet — the final target
        // stays safely locked in the "waiting room".
        // As soon as the active navigation finishes (Complete or Failed), `is_navigating` flips
        // to false, re-triggers this flush, and finally executes that 1000th request.
        if is_navigating {
            return;
        }
        if self.pending_theme_rebuild {
            self.rebuild_shell_browser_if_needed(hwnd);
            return;
        }

        // NOTE: The only extraction point for pending navigations:
        // We only reach here once `is_navigating == false`, ensuring the final coalesced
        // target (e.g. that 1000th click) is safely dispatched and taken, without collisions.
        if let Some(pending) = self.pending_browse.take() {
            self.browse_or_defer(hwnd, pending);
        }
    }

    /// Recreates `ShellBrowser` after a theme change once no navigation is in flight.
    ///
    /// See `docs/theme-hot-switch.md` for the full debounced rebuild and navigation-gating flow.
    fn rebuild_shell_browser_if_needed(&mut self, hwnd: HWND) {
        let is_dark_mode = theme::is_dark_mode();
        // Skip expensive ShellBrowser teardown and recreation if the effective dark mode state
        // didn't actually change. This guards against two common false alarms:
        // 1. Rapid flip-flops: User quickly toggled Dark -> Light -> Dark before the 300ms timer fired.
        // 2. Unrelated theme events: Windows broadcasted an accent color / wallpaper theme change
        //    that didn't alter the actual dark/light mode preference.
        // Recreating IExplorerBrowser loses user scroll position/selection and causes content flicker,
        // so avoid touching it unless absolutely necessary.
        if self.shell_browser_dark_mode == is_dark_mode {
            self.pending_theme_rebuild = false;
            return;
        }

        // NOTE: Don't kill the browser while it's still busy loading a folder!
        // (For example: a slow mechanical drive or network share that took longer than 300ms).
        // Forcibly destroying it mid-flight would crash or trigger ERROR_BUSY on its background threads.
        // Instead, bookmark `pending_theme_rebuild = true` and back off — as soon as loading finishes,
        // `flush_pending_browse()` will automatically catch this bookmark and rebuild safely.
        if self
            .shell_browser
            .as_ref()
            .is_some_and(ShellBrowser::is_navigating)
        {
            self.pending_theme_rebuild = true;
            return;
        }
        self.pending_theme_rebuild = false;

        let Some(events) = self.events.clone() else {
            return;
        };
        // Determine where the new browser should navigate to upon recreation:
        // 1. Priority 1 (pending_browse): If the user clicked a folder right before the theme change
        //    and navigation was deferred/in-flight, take it and finish that pending navigation.
        // 2. Priority 2 (current_folder): Otherwise, preserve the current folder so the user stays
        //    in place seamlessly.
        //
        // Note: Due to two-phase initialization, these fields are typed as Option. If neither is
        // available (e.g. triggered during early startup before on_create finishes, or during shutdown),
        // bail out defensively.
        let Some(folder) = self
            .pending_browse
            .take()
            .or_else(|| self.current_folder.clone())
        else {
            return;
        };

        let mut client_rect = RECT::default();
        let rect = if unsafe { GetClientRect(hwnd, &raw mut client_rect).is_ok() } {
            self.shell_browser_rect(
                client_rect.right - client_rect.left,
                client_rect.bottom - client_rect.top,
            )
        } else {
            RECT::default()
        };

        // Why tear down and recreate instead of just calling BrowseToObject/Refresh?
        // Because IExplorerBrowser is lazy: navigating to the same folder simply reuses the
        // existing file view window (DirectUIHWND), which stubbornly holds onto the old palette
        // it had when first created. Destroying and recreating it from scratch is currently the
        // only clean, working approach we found to force it to pick up the new theme colors.
        if let Some(mut old_browser) = self.shell_browser.take() {
            old_browser.destroy();
        }
        match Self::create_shell_browser(hwnd, &rect, &events) {
            Ok(new_browser) => {
                self.shell_browser_dark_mode = is_dark_mode;
                // A "lite" version of `browse_or_defer()` tailored specifically for this theme workaround:
                // 1. Silent: We omit `play_navigation_sound()` because the user didn't initiate a folder
                //    jump — triggering an audible click during a theme toggle would feel like a ghostly bug.
                // 2. No pending queue: This is a brand-new browser instance with no prior work in flight,
                //    so it cannot be in an ERROR_BUSY state.
                if let Err(err) = new_browser.browse_to_item(&folder) {
                    log::warn!("IExplorerBrowser::BrowseToObject failed on theme change: {err:?}");
                } else {
                    self.ignore_next_browse_echo = Some(folder.clone());
                    self.current_folder = Some(folder.clone());
                    self.appearance.update(hwnd, &folder);
                }
                self.shell_browser = Some(new_browser);
            }
            Err(err) => {
                log::warn!("Failed to recreate ShellBrowser on theme change: {err:?}");
            }
        }
    }

    /// Synchronizes `AddressBar` and `ShellBrowser` navigation events.
    ///
    /// See `docs/navigation-sync.md` for the full cross-thread sequence diagram and echo-suppression rules.
    fn drain_events(&mut self, hwnd: HWND) {
        let Some(queue) = self.events.clone() else {
            return;
        };

        while let Some(event) = queue.pop() {
            match event {
                AppEvent::AddressBarNavigated(folder) => {
                    // Ignore ghost events: if the user closed the window while this event
                    // was queued, the background STA thread already died and this COM object
                    // is a corpse. Skip it instead of crashing. (Also covers unplugged USBs).
                    let Ok(folder) = folder.resolve() else {
                        continue;
                    };
                    self.browse_or_defer(hwnd, folder);
                }
                AppEvent::ShellBrowserNavigated(item) => {
                    // Same ghost-event defense: safely discard if the COM item died before reaching here.
                    let Ok(item) = item.resolve() else {
                        continue;
                    };
                    // Swallow only the echo from our own `browse_to_item()` call; genuine
                    // ShellView navigations (even to the same folder via a shortcut) still run.
                    let is_echo = self
                        .ignore_next_browse_echo
                        .take()
                        .is_some_and(|expected| Self::is_same_shell_item(&expected, &item));
                    if is_echo {
                        continue;
                    }

                    let folder_changed = !self.is_current_folder(&item);
                    self.current_folder = Some(item.clone());
                    self.appearance.update(hwnd, &item);
                    play_navigation_sound();
                    if folder_changed
                        && let Some(address_bar) = self.address_bar.as_ref()
                        &&
                        // Trigger OnFolderChange event.
                        let Err(err) = address_bar.set_folder(&item)
                    {
                        log::warn!("IFileDialog::SetFolder failed: {err:?}");
                    }
                }
                AppEvent::ShellBrowserNavigationFailed => {
                    self.ignore_next_browse_echo = None;
                }
            }
        }

        self.flush_pending_browse(hwnd);
    }
}

impl WindowHandler for AppController {
    fn on_create(&mut self, hwnd: HWND) -> Result<()> {
        let client_rect = RECT::default();
        let events = EventQueue::new(hwnd);

        // Create ShellBrowser
        let shell_browser = Self::create_shell_browser(hwnd, &client_rect, &events)?;

        let initial_folder = default_launch_folder()?;
        shell_browser.browse_to_item(&initial_folder)?;

        // Create AddressBar
        let address_bar_events = events.clone();
        let address_bar = AddressBar::new(hwnd, &initial_folder, move |folder: &IShellItem| {
            if let Ok(agile) = AgileReference::new(folder).inspect_err(|err| {
                log::warn!("Failed to create AgileReference for AddressBar folder: {err:?}");
            }) {
                address_bar_events.push(AppEvent::AddressBarNavigated(agile));
            }
        })?;

        self.appearance.update(hwnd, &initial_folder);
        self.events = Some(events);
        self.shell_browser = Some(shell_browser);
        self.shell_browser_dark_mode = theme::is_dark_mode();
        self.address_bar = Some(address_bar);
        self.ignore_next_browse_echo = Some(initial_folder.clone());
        self.current_folder = Some(initial_folder);

        Ok(())
    }

    fn on_size(&mut self, _hwnd: HWND, width: i32, height: i32) {
        self.layout(width, height);
    }

    fn on_activate(&mut self, hwnd: HWND) {
        // Skip reporting activation if the window is already closing (so it won't become
        // the cascade anchor while shutting down) or if the coordinator IPC window handle is null.
        if self.window_state == WindowState::Closing || self.ipc_hwnd_raw == 0 {
            return;
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.ipc_hwnd_raw as *mut _)),
                WM_APP_WINDOW_ACTIVATED,
                WPARAM(self.window_id),
                LPARAM(hwnd.0 as isize),
            );
        }
    }

    fn on_close(&mut self, hwnd: HWND) -> bool {
        // Save placement BEFORE hiding: once we call SW_HIDE, GetWindowPlacement records
        // SW_HIDE instead of the real normal/maximized state. Transition to `Closing` so
        // `on_destroy` won't save again after the window is hidden, and a stray `WM_APP_LAYOUT`
        // can't re-show it.
        if self.window_state != WindowState::Closing {
            if self.window_state == WindowState::Shown {
                save_window_placement(hwnd);
            }
            self.window_state = WindowState::Closing;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        self.address_bar.as_ref().is_some_and(AddressBar::close)
    }

    /// Handles cross-thread lifecycle and queued UI messages for the host window.
    ///
    /// - `WM_APP_LAYOUT`: Restores placement and sizes child controls while hidden, then reveals
    ///   the window on the first pass (`ShowWindow`) to minimize startup content flicker.
    /// - `WM_APP_DIALOG_CLOSED`: Joins the `"address-bar-sta"` thread and destroys `ShellBrowser`
    ///   before calling `DestroyWindow`, ensuring no child control outlives `host_hwnd`.
    ///
    /// See `docs/window-lifecycle.md` for the full cross-thread startup/shutdown sequence diagram.
    fn on_app_message(&mut self, hwnd: HWND, msg: u32) {
        match msg {
            WM_APP_DIALOG_CLOSED => {
                self.address_bar.take();

                if let Some(mut shell_browser) = self.shell_browser.take() {
                    // NOTE: Do NOT call `ShellBrowser::destroy()` inside `ShellBrowser::Drop`!
                    // `Destroy()` tears down child HWNDs and OLE drag-drop, which requires `host_hwnd` to still be alive.
                    // If the window is forcefully killed (bypassing `WM_APP_DIALOG_CLOSED`), `Drop` runs at the very end
                    // of `main()` after `host_hwnd` is already dead — calling `Destroy()` there would touch a dead HWND.
                    //
                    // `Unadvise` here is purely a safe COM memory cleanup; it doesn't require `host_hwnd` to still be alive,
                    // so it's completely safe to call inside `Drop`.
                    shell_browser.destroy();
                }

                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            // Sent in only two places (from `src/shell/dialog.rs`):
            // 1. Once at startup on the first `OnFolderChange`, after we get `dlg_hwnd` and embed
            //    `IFileOpenDialog` into `host_hwnd` via `SetParent` (when `window_state == Hidden`:
            //    restores/cascades placement, lays out both controls, and calls `reveal_window()`
            //    for the first show).
            // 2. When `ReBarWindow32` fires `RBN_HEIGHTCHANGE` (e.g., DPI/toolbar height change,
            //    when `window_state == Shown`: only re-runs `layout()` to reposition `ShellBrowser`).
            WM_APP_LAYOUT => {
                // NOTE: Ignore any late `WM_APP_LAYOUT` posted by the background address bar thread
                // after the window has already started closing:
                //
                // Without this guard:
                //   on_close() sets `Closing` & hides window
                //   -> late WM_APP_LAYOUT arrives
                //   -> `== Hidden` is false (so `reveal_window()` won't pop it back up)
                //   -> still falls through to `GetClientRect()` + `layout()` on a dying window
                //      (wasted work, and any new code added below would also run during close)
                //
                // With this guard:
                //   on_close() sets `Closing` & hides window
                //   -> late WM_APP_LAYOUT arrives
                //   -> hits `== Closing` -> returns immediately, doing nothing
                if self.window_state == WindowState::Closing {
                    return;
                }

                // Apply the coordinator-computed placement on the first layout pass while still
                // hidden so controls can be laid out at the right size before the window appears.
                let initial_show_cmd = (self.window_state == WindowState::Hidden)
                    .then(|| apply_window_placement(hwnd, self.initial_placement));

                // Layout controls while the window is still hidden.
                //
                // NOTE: Do NOT remove this: even though ShowWindow triggers a WM_SIZE anyway,
                // doing it early here prevents the UI from visibly flashing on startup!
                let mut rect = RECT::default();
                if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_ok() {
                    self.layout(rect.right - rect.left, rect.bottom - rect.top);
                }

                if let Some(show_cmd) = initial_show_cmd {
                    self.window_state = WindowState::Shown;
                    reveal_window(hwnd, show_cmd, self.is_duplicate);
                }
            }
            WM_APP_EVENT => {
                self.drain_events(hwnd);
            }
            WM_APP_REFRESH => {
                if let Some(shell_browser) = self.shell_browser.as_ref()
                    && let Err(err) = shell_browser.refresh()
                {
                    log::warn!("IShellView::Refresh failed: {err:?}");
                }
            }
            _ => {}
        }
    }

    fn on_destroy(&mut self, hwnd: HWND) {
        // Disarm any in-flight theme rebuild timer before teardown.
        // If the user closes the window (e.g. Alt+F4) within the 300ms debounce window after a
        // theme toggle, the timer would otherwise fire into a dying or dead controller, causing
        // an access violation / crash.
        unsafe {
            let _ = KillTimer(Some(hwnd), THEME_REBUILD_TIMER_ID);
        }

        // NOTE:
        // This is a fallback save: normal closes (Close Button / Alt+F4 / Ctrl+W) already saved in `on_close`
        // and transitioned to `Closing`. Keep this because some paths (e.g., direct `DestroyWindow`
        // or abnormal teardown) skip `on_close` and jump straight here — without it,
        // the user's window size and position would be lost.
        if self.window_state == WindowState::Shown {
            save_window_placement(hwnd);
        }

        // Fallback cleanup: under normal exit, WM_APP_DIALOG_CLOSED already took the address bar.
        // This is just a safety net in case the window gets forcefully killed from outside.
        self.address_bar.take();
    }

    fn on_theme_changed(&mut self, hwnd: HWND) {
        // Debounce rapid theme toggles so we never tear down and recreate `IExplorerBrowser`
        // multiple times while its background COM worker threads are still initializing.
        unsafe {
            let _ = SetTimer(
                Some(hwnd),
                THEME_REBUILD_TIMER_ID,
                THEME_REBUILD_DELAY_MS,
                None,
            );
        }
    }

    fn on_timer(&mut self, hwnd: HWND, timer_id: usize) {
        if timer_id != THEME_REBUILD_TIMER_ID {
            return;
        }

        let _ = unsafe { KillTimer(Some(hwnd), THEME_REBUILD_TIMER_ID) };
        self.rebuild_shell_browser_if_needed(hwnd);
    }

    fn translate_accelerator(&self, hwnd: HWND, msg: &MSG) -> bool {
        if msg.message == WM_KEYDOWN {
            let mods = Modifiers::current();
            // Plain `F5`: refresh the current view.
            if msg.wParam.0 == VK_F5.0 as usize && mods.is_empty() {
                if let Some(shell_browser) = self.shell_browser.as_ref()
                    && let Err(err) = shell_browser.refresh()
                {
                    log::warn!("IShellView::Refresh failed: {err:?}");
                }
                return true;
            }

            // `Ctrl+W`: close the window.
            if msg.wParam.0 == VK_W.0 as usize && mods == Modifiers::CTRL {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return true;
            }
        }

        if let Some(shell_browser) = self.shell_browser.as_ref() {
            // Built-in `IShellView` accelerators (e.g., `Ctrl+C/V`, `Delete`, `F2`).
            if shell_browser.translate_accelerator(msg) {
                return true;
            }

            // `Backspace` / `Alt+Left/Right/Up`: navigate file view via AddressBar.
            if let Some(action) = shell_browser.view_nav_action(msg) {
                // # Throttle navigation shortcut repeat-rate
                //
                // Holding down Backspace / Alt+Arrow triggers rapid auto-repeat keystrokes every ~30ms.
                // Check if (now - last_press >= 180ms) or first press:
                // - If < 180ms: drop the key to prevent leaping multiple levels at once.
                // - If >= 180ms: record timestamp and trigger navigation.
                let now = Instant::now();
                let cooldown_ok = self
                    .nav_cooldown_timer
                    .get()
                    .is_none_or(|prev| now.duration_since(prev) >= NAV_KEY_COOLDOWN);
                if cooldown_ok
                    && !shell_browser.is_navigating()
                    && let Some(address_bar) = self.address_bar.as_ref()
                {
                    self.nav_cooldown_timer.set(Some(now));
                    match action {
                        ViewNavAction::Back => address_bar.go_back(),
                        ViewNavAction::Forward => address_bar.go_forward(),
                        ViewNavAction::Up => address_bar.go_up(),
                    }
                }
                return true;
            }
        }
        false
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
fn reveal_window(hwnd: HWND, show_cmd: SHOW_WINDOW_CMD, bring_to_front: bool) {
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

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct InstanceGuard {
    _mutex: HandleGuard,
    ready_event: HandleGuard,
}

impl InstanceGuard {
    fn signal_ipc_ready(&self) {
        unsafe {
            let _ = SetEvent(self.ready_event.0);
        }
    }
}

enum InstanceAcquire {
    Primary(InstanceGuard),
    ForwardedToExisting,
}

/// Checks whether an Explorer Lite instance is already running.
///
/// Returns `ForwardedToExisting` if we told the running instance to open a new window
/// (so this process can exit), or `Primary` if this process should run as the main instance.
///
/// # Flow
///
/// ```text
/// │
/// ├── 1. Create or open the named mutex (CreateMutexW):
/// │    ├── No error               -> we're the first instance (`mutex_exists == false`).
/// │    └── ERROR_ALREADY_EXISTS   -> another instance already created it (`mutex_exists == true`).
/// │    (Note: `HandleGuard` keeps the mutex handle open for the app's lifetime so the mutex
/// │     stays alive, and closes it automatically on exit.)
/// │
/// ├── 2. Create or open the shared `ready_event` (CreateEventW, manual-reset = true, initial = false):
/// │    ├── Where it lives: it's a Windows kernel object (not inside any single process's memory).
/// │    │                   The `Local\` prefix scopes it to the current user login session, and
/// │    │                   Windows automatically destroys it once every process closes its handle.
/// │    ├── What it's for: doesn't carry messages itself — it only tells later launches:
/// │    │                  "the primary's IPC window is ready; go call FindWindowW and post to it."
/// │    ├── Despite the name `CreateEventW`, all launches run this exact same line:
/// │    │   ├── 1st launch: no event named IPC_READY_EVENT exists yet -> Windows creates a new one
/// │    │   │               in the unsignaled (false) state until `signal_ipc_ready()` is called.
/// │    │   └── 2nd+ launch: an event with that exact name already exists -> Windows does NOT create
/// │    │                    a second one and does NOT reset it to `false`. It just returns a handle
/// │    │                    pointing to the exact same event object so both processes share state.
/// │    └── Why manual-reset = true?
/// │        ├── false (auto-reset): once WaitForSingleObject returns WAIT_OBJECT_0 to the 2nd launch,
/// │        │                       Windows automatically resets it back to unsignaled — so a 3rd
/// │        │                       launch would wait 3s and time out.
/// │        └── true (manual-reset): once signaled, it stays signaled unless we call ResetEvent,
/// │                                 so the 2nd, 3rd, 4th... launches all pass in 0ms.
/// │
/// └── 3. Forward to existing instance, or fall back to becoming `Primary`:
///      ├── `mutex_exists && notify_existing_instance()` == true  -> return `ForwardedToExisting` (caller exits).
///      └── Otherwise (1st launch, or forwarding timed out/failed) -> wrap both handles in `InstanceGuard`
///                                                                    and return `Primary` so they stay alive
///                                                                    while this instance runs.
/// ```
fn try_acquire_single_instance() -> Result<InstanceAcquire> {
    let mutex = HandleGuard(unsafe { CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX)? });
    let mutex_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

    let ready_event = HandleGuard(unsafe { CreateEventW(None, true, false, IPC_READY_EVENT)? });
    if mutex_exists && notify_existing_instance(ready_event.0) {
        return Ok(InstanceAcquire::ForwardedToExisting);
    }

    Ok(InstanceAcquire::Primary(InstanceGuard {
        _mutex: mutex,
        ready_event,
    }))
}

/// Forwards a "new window" request to an already-running primary instance.
///
/// Returns `true` if the request was posted (so this process can exit immediately),
/// or `false` if forwarding failed (so this process falls back to launching directly).
///
/// # Flow
///
/// ```text
/// │
/// ├── 1. Wait for `ready_event` (WaitForSingleObject, max 3000ms):
/// │    ├── Already running -> returns WAIT_OBJECT_0 immediately (0ms).
/// │    ├── Still starting  -> e.g., app wasn't open yet and user launches it multiple times
/// │    │                      at once (or cold start is slow). `try_acquire_single_instance()`
/// │    │                      acquires the mutex and creates `ready_event` (unsignaled) BEFORE
/// │    │                      hooks, OLE, and the IPC window:
/// │    │                        t=0ms:  1st launch grabs mutex, still running HookGuard/OleGuard init
/// │    │                        t=5ms:  2nd/3rd launch sees mutex exists -> waits here
/// │    │                        t=50ms: 1st launch creates IPC window & calls signal_ipc_ready()
/// │    │                                -> waiting launches wake up (so FindWindowW won't miss)
/// │    └── Timeout/error   -> e.g., primary hung or crashed before calling signal_ipc_ready();
/// │                           logs a warning and returns false to launch directly.
/// │
/// ├── 2. Find the primary's IPC window (FindWindowW by IPC_WINDOW_CLASS_NAME):
/// │    └── If missing or null (e.g., primary somehow got closed right after signaling ready),
/// │        logs a warning and returns false to launch directly.
/// │
/// ├── 3. Grant foreground focus rights to the primary PID (AllowSetForegroundWindow):
/// │    └── e.g., user was working in Chrome, then launched a second instance of Explorer Lite.
/// │        Windows blocks background processes from stealing focus, so we manually hand this
/// │        new launch's focus right over to the primary PID — letting the new window pop to
/// │        the front instead of only flashing in the taskbar.
/// │
/// └── 4. Post `WM_APP_NEW_WINDOW` to `ipc_hwnd` (PostMessageW):
///      ├── Ok  -> returns true  (caller exits; primary opens the new window)
///      └── Err -> returns false (caller falls back to launching directly)
/// ```
fn notify_existing_instance(ready_event: HANDLE) -> bool {
    let wait = unsafe { WaitForSingleObject(ready_event, IPC_READY_TIMEOUT_MS) };
    if wait != WAIT_OBJECT_0 {
        log::warn!("Timed out waiting for existing instance IPC window; launching directly");
        return false;
    }

    let Ok(ipc_hwnd) = (unsafe { FindWindowW(IPC_WINDOW_CLASS_NAME, None) }) else {
        log::warn!("Existing instance signaled ready, but IPC window was not found");
        return false;
    };
    if ipc_hwnd.0.is_null() {
        return false;
    }

    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(ipc_hwnd, Some(&raw mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }

    unsafe { PostMessageW(Some(ipc_hwnd), WM_APP_NEW_WINDOW, WPARAM(0), LPARAM(0)) }.is_ok()
}

struct WindowEntry {
    /// Coordinator-assigned ID for this window (sent back in `WM_APP_WINDOW_ACTIVATED` / `WM_APP_WINDOW_EXITED`).
    id: usize,
    /// Raw `HWND` of the window; `0` until it sends its first `WM_APP_WINDOW_ACTIVATED` message.
    hwnd_raw: usize,
    /// Handle for this window's dedicated UI thread, joined when the window closes.
    handle: JoinHandle<()>,
}

#[derive(Default)]
struct CoordinatorState {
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
    /// Spawns a new dedicated UI thread for a top-level Explorer Lite window, reserves its
    /// initial placement synchronously on the coordinator thread, and records it in `self.threads`.
    fn spawn_window_thread(&mut self, ipc_hwnd: HWND) {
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

    fn join_all(&mut self) {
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
fn create_ipc_window(state: &mut CoordinatorState) -> Result<HWND> {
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

fn run() -> Result<()> {
    // 1. Reuse an already running instance instead of keeping a duplicate process alive.
    let instance_guard = match try_acquire_single_instance()? {
        InstanceAcquire::Primary(guard) => guard,
        InstanceAcquire::ForwardedToExisting => return Ok(()),
    };

    // 2. Install process-wide classic appearance and menu hooks once for all windows.
    let _hooks = HookGuard::install()?;

    // 3. Create the hidden IPC coordinator window and wake any waiting secondary launches.
    let mut state = Box::new(CoordinatorState::default());
    let ipc_hwnd = create_ipc_window(&mut state)?;

    // Open the `IPC_READY_EVENT` gate now that `ipc_hwnd` exists so waiting secondary launches
    // can proceed to `FindWindowW`. See the doc comment on `notify_existing_instance` for the
    // waiting and forwarding flow.
    instance_guard.signal_ipc_ready();

    // 4. Spawn the first window thread.
    state.spawn_window_thread(ipc_hwnd);
    // NOTE:
    // If spawning the thread fails, `spawn_window_thread` only logs the error and skips
    // `self.threads.push((window_id, handle))`. Without this guard, we'd enter `GetMessageW`
    // with 0 windows and stay stuck in the background forever (no window to send
    // `WM_APP_WINDOW_EXITED` and tell this coordinator to exit).
    if state.threads.is_empty() {
        unsafe {
            let _ = DestroyWindow(ipc_hwnd);
        }
        return Ok(());
    }

    // 5. Run the message loop for `ipc_hwnd`, keeping the process alive until
    // `handle_window_exited` posts `WM_QUIT` after the last window closes (`GetMessageW` returns 0).
    //
    // # Why a message loop instead of returning or just calling `join()` on the window thread(s)?
    // - Returning from `run()` immediately exits the process and kills all window threads.
    // - Blocking in `join()` leaves nobody reading `ipc_hwnd`'s queue, so duplicate launches
    //   sending `WM_APP_NEW_WINDOW` would be ignored.
    // - `GetMessageW` sleeps at 0% CPU when idle and wakes right away to dispatch incoming
    //   messages (`WM_APP_NEW_WINDOW`, `WM_APP_WINDOW_EXITED`, etc.) to `ipc_wnd_proc`.
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&raw mut msg, None, 0, 0).0 };
        match ret {
            0 => break,
            -1 => return Err(windows::core::Error::from_thread()),
            _ => unsafe {
                DispatchMessageW(&raw const msg);
            },
        }
    }

    // Safety net for abnormal exits:
    // - Normal exit: `handle_window_exited()` already removed and joined every thread before
    //   posting `WM_QUIT`, so `self.threads` is empty and this does nothing.
    // - Early `WM_QUIT`: if something externally exits the loop above while window threads are
    //   still running, wait for them to finish teardown instead of killing them mid-exit.
    state.join_all();

    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    if let Err(err) = run() {
        log::error!("Application exited with fatal error: {err:?}");
        std::process::exit(1);
    }
}
