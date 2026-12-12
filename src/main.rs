//! "Native" file manager for Windows.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod core;
pub mod shell;
pub mod ui;

use crate::core::com::OleGuard;
use crate::core::hook::HookGuard;
use crate::shell::appearance::WindowAppearance;
use crate::shell::browser::{ShellBrowser, default_launch_folder};
use crate::shell::dialog::{AddressBar, WM_APP_DIALOG_CLOSED, WM_APP_LAYOUT, WM_APP_REFRESH};
use crate::shell::sound::play_navigation_sound;
use crate::ui::placement::{restore_window_placement, save_window_placement};
use crate::ui::window::{MainWindow, WindowHandler};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_F5, VK_MENU, VK_SHIFT, VK_W,
};
use windows::Win32::UI::Shell::{IShellItem, SICHINT_CANONICAL};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetClientRect, MSG, PostMessageW, ShowWindow, WM_APP, WM_CLOSE, WM_KEYDOWN,
};
use windows::core::{AgileReference, Result};

const WM_APP_EVENT: u32 = WM_APP + 3;

/// High-level UI events routed to `AppController`.
enum AppEvent {
    AddressBarNavigated(AgileReference<IShellItem>),
    ShellBrowserNavigated(AgileReference<IShellItem>),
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

/// Main application controller holding window and shell state.
#[derive(Default)]
pub struct AppController {
    shell_browser: Option<ShellBrowser>,
    address_bar: Option<AddressBar>,
    events: Option<EventQueue>,
    current_folder: Option<IShellItem>,
    appearance: WindowAppearance,
    shown: bool,
}

impl AppController {
    fn layout(&self, width: i32, height: i32) {
        let address_bar_height = if let Some(address_bar) = self.address_bar.as_ref() {
            address_bar.resize(width);
            address_bar.height()
        } else {
            0
        };

        if let Some(shell_browser) = self.shell_browser.as_ref() {
            let rect = RECT {
                left: 0,
                top: address_bar_height,
                right: width,
                bottom: height.max(address_bar_height),
            };
            if let Err(err) = shell_browser.set_rect(&rect) {
                log::warn!("IExplorerBrowser::SetRect failed: {err:?}");
            }
        }
    }

    fn is_current_folder(&self, item: &IShellItem) -> bool {
        self.current_folder
            .as_ref()
            .is_some_and(|current_folder| unsafe {
                current_folder.Compare(item, SICHINT_CANONICAL.0 as u32) == Ok(0)
            })
    }

    /// Keeps the top address bar (`IFileDialog`) and bottom file view (`IExplorerBrowser`) in sync.
    ///
    /// # Why echo suppression is needed
    ///
    /// Both `IFileDialog` and `IExplorerBrowser` cannot distinguish between user-driven navigation
    /// and programmatic calls (`SetFolder` / `BrowseToObject`). They unconditionally fire
    /// `OnFolderChange` / `OnNavigationComplete` whenever a folder change finishes.
    /// Without suppression, they would ping-pong each other into an infinite loop:
    /// `AddressBar` -> `ShellBrowser` -> `AddressBar` -> `ShellBrowser`...
    ///
    /// The synchronization flow is split into two routes:
    ///
    /// ```text
    /// Route 1: User navigates from the top address bar (typing a path / clicking breadcrumbs)
    /// │
    /// ├── 1. IFileDialog fires OnFolderChange
    /// │    └──> Push AddressBarNavigated + post WM_APP_EVENT
    /// │
    /// ├── 2. drain_events handles AddressBarNavigated (no same-folder check, so clicking the
    /// │    │ current breadcrumb still reloads the view like native Explorer)
    /// │    ├──> Update current_folder and call shell_browser.browse_to_item()
    /// │    └──> IExplorerBrowser finishes navigating and fires OnNavigationComplete (echo)
    /// │
    /// └── 3. Echo enters drain_events as ShellBrowserNavigated
    ///      └──> is_current_folder() == true -> continue / drop (sync complete)
    /// ```
    ///
    /// ```text
    /// Route 2: User navigates from the bottom file view (double-clicking / tree / Back & Forward)
    /// │
    /// ├── 1. IExplorerBrowser fires OnNavigationComplete
    /// │    └──> Push ShellBrowserNavigated + post WM_APP_EVENT
    /// │
    /// ├── 2. drain_events handles ShellBrowserNavigated
    /// │    ├──> is_current_folder() == true  -> continue / drop (suppresses echo / same-folder)
    /// │    └──> is_current_folder() == false -> update current_folder and call address_bar.set_folder()
    /// │
    /// ├── 3. set_folder() performs passive sync
    /// │    ├──> Store target in ignore_next_folder beforehand (cleared if SetFolder fails)
    /// │    └──> Call IFileDialog::SetFolder(), which triggers OnFolderChange (echo)
    /// │
    /// └── 4. OnFolderChange handles the echo
    ///      └──> Matches & clears ignore_next_folder -> swallowed immediately, never queued (sync complete)
    /// ```
    fn drain_events(&mut self, hwnd: HWND) {
        let Some(queue) = self.events.clone() else {
            return;
        };

        while let Some(event) = queue.pop() {
            match event {
                AppEvent::AddressBarNavigated(folder) => {
                    let Ok(folder) = folder.resolve() else {
                        continue;
                    };
                    self.current_folder = Some(folder.clone());
                    self.appearance.update(hwnd, &folder);
                    if let Some(shell_browser) = self.shell_browser.as_ref() {
                        // Trigger OnNavigationComplete event.
                        if let Err(err) = shell_browser.browse_to_item(&folder) {
                            log::warn!("IExplorerBrowser::BrowseToObject failed: {err:?}");
                        } else {
                            play_navigation_sound();
                        }
                    }
                }
                AppEvent::ShellBrowserNavigated(item) => {
                    let Ok(item) = item.resolve() else {
                        continue;
                    };
                    if self.is_current_folder(&item) {
                        continue;
                    }
                    self.current_folder = Some(item.clone());
                    self.appearance.update(hwnd, &item);
                    play_navigation_sound();
                    if let Some(address_bar) = self.address_bar.as_ref()
                        &&
                        // Trigger OnFolderChange event.
                        let Err(err) = address_bar.set_folder(&item)
                    {
                        log::warn!("IFileDialog::SetFolder failed: {err:?}");
                    }
                }
            }
        }
    }
}

impl WindowHandler for AppController {
    fn on_create(&mut self, hwnd: HWND) -> Result<()> {
        let client_rect = RECT::default();
        let events = EventQueue::new(hwnd);

        let shell_browser_events = events.clone();
        let shell_browser = ShellBrowser::new(hwnd, &client_rect, move |item| {
            if let Ok(agile) = AgileReference::new(item).inspect_err(|err| {
                log::warn!("Failed to create AgileReference for ShellBrowser item: {err:?}");
            }) {
                shell_browser_events.push(AppEvent::ShellBrowserNavigated(agile));
            }
        })?;

        let initial_folder = default_launch_folder()?;
        shell_browser.browse_to_item(&initial_folder)?;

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
        self.address_bar = Some(address_bar);
        self.current_folder = Some(initial_folder);

        Ok(())
    }

    fn on_size(&mut self, _hwnd: HWND, width: i32, height: i32) {
        self.layout(width, height);
    }

    fn on_close(&mut self, _hwnd: HWND) -> bool {
        self.address_bar.as_ref().is_some_and(AddressBar::close)
    }

    /// Cross-thread lifecycle of the host window and the embedded `IFileOpenDialog` (`"address-bar-sta"`):
    ///
    /// # Why this looks complex
    ///
    /// `IFileOpenDialog::Show()` blocks whatever thread it runs on inside its own modal loop.
    /// If we ran it on the main thread, `ShellBrowser`'s shortcuts (Ctrl+C, Delete, F2) would freeze!
    /// So we banish the dialog to a background STA thread, strip its borders, and stuff it into our window.
    ///
    /// ```text
    /// Startup: Two threads race in parallel, then meet at `WM_APP_LAYOUT` for a zero-flicker show
    /// │
    /// ├── 1. [Main Thread] `main.rs: run()` calls `MainWindow::create(controller)`
    /// │    └──> `CreateWindowExW` creates the host window (still HIDDEN, no `WS_VISIBLE` yet)
    /// │         └──> Windows synchronously fires `WM_CREATE` -> calls `AppController::on_create()`
    /// │
    /// ├── 2. [Main Thread] `on_create()` spawns both controls
    /// │    ├──> Creates bottom `ShellBrowser::new()` on this main thread
    /// │    └──> Calls `AddressBar::new()` -> spawns `"address-bar-sta"` thread & blocks at `wait_for_init()`
    /// │         (Pumps UI messages to prevent deadlocks if COM setup queries `host_hwnd` via `SendMessage`!)
    /// │         └──> [STA Thread] `run_dialog_sta_thread()`:
    /// │              ├── Sets up STA COM (`ComGuard`) & thread DWM hook (disables dialog popup animation)
    /// │              ├── Creates `IFileOpenDialog` & hooks up `DialogEvents`
    /// │              └── Calls `init_signal.complete(Ok(()))` (stashes result & sets Event green light)
    /// │                  └──> Unblocks `wait_for_init()` -> `AddressBar::new()` returns!
    /// │                  (Note: at this exact moment, `AddressBar` is just an empty shell; `dlg_hwnd` is still 0!)
    /// │
    /// ├── 3. [Parallel Race: Both threads now run at the SAME time!]
    /// │    ├── Track A [Main Thread]:
    /// │    │    └──> `MainWindow::create()` returns -> immediately enters `MainWindow::run_message_loop()`
    /// │    │         (Keyboard shortcuts via `IShellView::TranslateAccelerator` are now 100% free & working!)
    /// │    │
    /// │    └── Track B [STA Thread]:
    /// │         └──> Calls `dialog.Show(None)` (locks itself inside the dialog's own modal loop)
    /// │              └──> First `DialogEvents::OnFolderChange()` fires (dialog HWND is born, not on screen yet):
    /// │                   ├── Strips popup borders/titlebar -> turns dialog into a `WS_CHILD` control
    /// │                   ├── Reparents it into our hidden host (`SetParent(dlg_hwnd, host_hwnd)`)
    /// │                   ├── If the main thread already requested a jump (e.g. "C:\Windows") before `dlg_hwnd`
    /// │                   │   existed, re-posts `WM_APP_SET_FOLDER` so that early jump isn't lost!
    /// │                   └── Posts `WM_APP_LAYOUT` to `host_hwnd` ("I'm grafted in, go ahead and show!")
    /// │
    /// └── 4. [Meetup] Main thread picks up `WM_APP_LAYOUT` in `run_message_loop()` -> routed here:
    ///      ├── Restores saved window position/size (kept `SW_HIDE`) & sizes both controls cleanly
    ///      └── Calls `ShowWindow(hwnd, show_cmd)` -> reveals the finished window in one shot
    /// ```
    ///
    /// ```text
    /// Shutdown: Why trying to close the window doesn't destroy it right away
    /// │
    /// ├── 1. [Main Thread] User tries to close the window (e.g. Alt+F4 -> `WM_CLOSE`) -> `on_close()` returns `true`
    /// │    └──> Why wait? The child dialog is still alive inside `host_hwnd` on another thread!
    /// │         Destroying `host_hwnd` now would crash the child dialog (dangling parent).
    /// │         Instead, we call `address_bar.close()` -> posts a fake `IDCANCEL` click to `dlg_hwnd`.
    /// │
    /// ├── 2. [STA Thread] Modal loop sees `IDCANCEL` and wakes up
    /// │    ├── `dialog.Show(None)` finally unblocks and returns
    /// │    ├── Unadvises events & EXPLICITLY runs `drop(dialog)` BEFORE telling the main thread to tear down
    /// │    │   (guarantees the child COM object dies safely while `host_hwnd` is still alive!)
    /// │    └── Posts `WM_APP_DIALOG_CLOSED` to `host_hwnd` ("I'm completely done!"), then exits thread
    /// │
    /// ├── 3. [Main Thread] Receives `WM_APP_DIALOG_CLOSED` -> routed here:
    /// │    ├── `self.address_bar.take()` -> `Drop` calls `handle.join()` (waits until STA thread is 100% dead)
    /// │    ├── `shell_browser.destroy()` -> tears down `IExplorerBrowser` while `host_hwnd` is still alive
    /// │    └── NOW it's safe! Calls `DestroyWindow(hwnd)` -> triggers `WM_DESTROY`
    /// │
    /// └── 4. [Main Thread] `WM_DESTROY` fires
    ///      └──> `on_destroy()` saves window position -> `MainWindow` posts `PostQuitMessage(0)` -> clean exit!
    /// ```
    fn on_app_message(&mut self, hwnd: HWND, msg: u32) {
        match msg {
            WM_APP_DIALOG_CLOSED => {
                self.address_bar.take();

                if let Some(mut shell_browser) = self.shell_browser.take() {
                    shell_browser.destroy();
                }

                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            WM_APP_LAYOUT => {
                // Restore saved placement on the first layout pass while still hidden so
                // controls can be laid out at the restored size before the window appears.
                let initial_show_cmd = (!self.shown).then(|| restore_window_placement(hwnd));

                // Layout controls while the window is still hidden.
                // Do NOT remove this: even though ShowWindow triggers a WM_SIZE anyway,
                // doing it early here prevents the UI from visibly flashing on startup!
                let mut rect = RECT::default();
                if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_ok() {
                    self.layout(rect.right - rect.left, rect.bottom - rect.top);
                }

                if let Some(show_cmd) = initial_show_cmd {
                    self.shown = true;
                    unsafe {
                        let _ = ShowWindow(hwnd, show_cmd);
                        let _ = UpdateWindow(hwnd);
                    }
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
        if self.shown {
            save_window_placement(hwnd);
        }
        // Fallback cleanup: under normal exit, WM_APP_DIALOG_CLOSED already took the address bar.
        // This is just a safety net in case the window gets forcefully killed from outside.
        self.address_bar.take();
    }

    fn translate_accelerator(&self, hwnd: HWND, msg: &MSG) -> bool {
        if msg.message == WM_KEYDOWN {
            // `GetKeyState` sets the highest bit (sign bit) to 1 when a key is pressed down.
            // Because the highest bit is the sign bit, any number with that bit set becomes a negative value.
            // So `< 0` simply checks if the key is currently held down.
            let is_ctrl_pressed = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            let is_alt_pressed = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
            let is_shift_pressed = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;

            if msg.wParam.0 == VK_F5.0 as usize
                && !is_ctrl_pressed
                && !is_alt_pressed
                && !is_shift_pressed
            {
                if let Some(shell_browser) = self.shell_browser.as_ref()
                    && let Err(err) = shell_browser.refresh()
                {
                    log::warn!("IShellView::Refresh failed: {err:?}");
                }
                return true;
            }

            if msg.wParam.0 == VK_W.0 as usize
                && is_ctrl_pressed
                && !is_alt_pressed
                && !is_shift_pressed
            {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return true;
            }
        }

        if let Some(shell_browser) = self.shell_browser.as_ref() {
            if shell_browser.translate_accelerator(msg) {
                return true;
            }
            if shell_browser.is_view_backspace(msg) {
                if let Some(address_bar) = self.address_bar.as_ref() {
                    address_bar.go_back();
                }
                return true;
            }
        }
        false
    }
}

fn run() -> Result<()> {
    // 1. Install process-wide classic appearance and menu hooks
    let _hooks = HookGuard::install()?;

    // 2. Initialize OLE
    let _ole = OleGuard::new()?;

    // 3. Create the main application window with safe state binding
    let controller = AppController::default();
    let window = MainWindow::create(controller)?;

    // 4. Run the message pump
    let _exit_code = window.run_message_loop()?;

    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    if let Err(err) = run() {
        log::error!("Application exited with fatal error: {err:?}");
        std::process::exit(1);
    }
}
