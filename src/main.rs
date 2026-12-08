//! Explorer Lite

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod core;
pub mod shell;
pub mod ui;

use crate::core::com::ComGuard;
use crate::core::hook::HookGuard;
use crate::shell::appearance::WindowAppearance;
use crate::shell::browser::{ShellBrowser, default_launch_folder};
use crate::shell::dialog::{AddressBar, WM_APP_LAYOUT, WM_APP_REFRESH};
use crate::ui::placement::{restore_window_placement, save_window_placement};
use crate::ui::window::{MainWindow, WindowHandler};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Shell::{IShellItem, SICHINT_CANONICAL};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetClientRect, PostMessageW, ShowWindow, WM_APP,
};
use windows::core::{AgileReference, Result};

const WM_APP_START_DIALOG: u32 = WM_APP + 2;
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
    address_bar: Option<Rc<AddressBar>>,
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
    /// Why echo suppression is needed:
    ///   Both `IFileDialog` and `IExplorerBrowser` cannot distinguish between user-driven navigation
    ///   and programmatic calls (`SetFolder` / `BrowseToObject`). They unconditionally fire
    ///   `OnFolderChange` / `OnNavigationComplete` whenever a folder change finishes.
    ///   Without suppression, they would ping-pong each other into an infinite loop:
    ///   `AddressBar` -> `ShellBrowser` -> `AddressBar` -> `ShellBrowser`...
    ///
    /// The synchronization flow is split into two routes:
    ///
    /// Route 1: User navigates from the top address bar (typing a path / clicking breadcrumbs)
    /// │
    /// ├── 1. `IFileDialog` fires `OnFolderChange`
    /// │    └──> Push `AddressBarNavigated` + post `WM_APP_EVENT`
    /// │
    /// ├── 2. `drain_events` handles `AddressBarNavigated` (no same-folder check, so clicking the
    /// │    │ current breadcrumb still reloads the view like native Explorer)
    /// │    ├──> Update `current_folder` and call `shell_browser.browse_to_item()`
    /// │    └──> `IExplorerBrowser` finishes navigating and fires `OnNavigationComplete` (echo)
    /// │
    /// └── 3. Echo enters `drain_events` as `ShellBrowserNavigated`
    ///      └──> `is_current_folder()` == true -> continue / drop (sync complete)
    ///
    ///
    /// Route 2: User navigates from the bottom file view (double-clicking / tree / Back & Forward)
    /// │
    /// ├── 1. `IExplorerBrowser` fires `OnNavigationComplete`
    /// │    └──> Push `ShellBrowserNavigated` + post `WM_APP_EVENT`
    /// │
    /// ├── 2. `drain_events` handles `ShellBrowserNavigated`
    /// │    ├──> `is_current_folder()` == true  -> continue / drop (suppresses echo / same-folder)
    /// │    └──> `is_current_folder()` == false -> update `current_folder` and call `address_bar.set_folder()`
    /// │
    /// ├── 3. `set_folder()` performs passive sync
    /// │    ├──> Store target in `ignore_next_folder` beforehand (cleared if `SetFolder` fails)
    /// │    └──> Call `IFileDialog::SetFolder()`, which triggers `OnFolderChange` (echo)
    /// │
    /// └── 4. `OnFolderChange` handles the echo
    ///      └──> Matches & clears `ignore_next_folder` -> swallowed immediately, never queued (sync complete)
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
                    if let Some(shell_browser) = self.shell_browser.as_ref()
                        &&
                       // Trigger OnNavigationComplete event.
                        let Err(err) = shell_browser.browse_to_item(&folder)
                    {
                        log::warn!("IExplorerBrowser::BrowseToObject failed: {err:?}");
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
        let address_bar = Rc::new(AddressBar::new(
            hwnd,
            &initial_folder,
            move |folder: &IShellItem| {
                if let Ok(agile) = AgileReference::new(folder).inspect_err(|err| {
                    log::warn!("Failed to create AgileReference for AddressBar folder: {err:?}");
                }) {
                    address_bar_events.push(AppEvent::AddressBarNavigated(agile));
                }
            },
        )?);

        self.appearance.update(hwnd, &initial_folder);
        self.events = Some(events);
        self.shell_browser = Some(shell_browser);
        self.address_bar = Some(address_bar);
        self.current_folder = Some(initial_folder);

        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_START_DIALOG, WPARAM(0), LPARAM(0));
        }

        Ok(())
    }

    fn on_size(&mut self, _hwnd: HWND, width: i32, height: i32) {
        self.layout(width, height);
    }

    fn on_close(&mut self, _hwnd: HWND) -> bool {
        self.address_bar
            .as_ref()
            .is_some_and(|address_bar| address_bar.close())
    }

    /// Lifecycle of the embedded `IFileOpenDialog`:
    ///
    /// Startup: Why the host window stays hidden until `WM_APP_LAYOUT`
    /// │
    /// ├── 1. `on_create` creates `ShellBrowser` & `AddressBar` (host window is still hidden)
    /// │    └──> Posts `WM_APP_START_DIALOG`
    /// │
    /// ├── 2. `WM_APP_START_DIALOG` calls `address_bar.show()`
    /// │    └──> Blocks here inside `IFileOpenDialog`'s own message loop until the app closes
    /// │
    /// ├── 3. First `OnFolderChange` fires inside `show()` (dialog exists, not on screen yet)
    /// │    └──> Turns dialog into `WS_CHILD`, embeds it into the hidden host, posts `WM_APP_LAYOUT`
    /// │
    /// └── 4. `WM_APP_LAYOUT` lays out both the address bar and file view
    ///      └──> Calls `ShowWindow(SW_SHOW)` to reveal the finished window with no startup jump
    ///
    ///
    /// Shutdown: Why closing goes through `WM_APP_START_DIALOG` instead of destroying right away
    /// │
    /// ├── 1. User clicks the Window Close button -> `on_close` catches `WM_CLOSE` (doesn't destroy host yet)
    /// │    └──> Calls `address_bar.close()`, which sends `IDCANCEL` to the dialog
    /// │
    /// ├── 2. `IFileOpenDialog` unblocks!
    /// │    └──> `address_bar.show()` finishes, execution moves to the very next lines
    /// │
    /// ├── 3. The lines right below `show()` clean up in order:
    /// │    └──> Drops `address_bar` -> destroys `shell_browser` -> calls `DestroyWindow(hwnd)`
    /// │
    /// └── 4. `WM_DESTROY` fires
    ///      └──> `on_destroy` -> `MainWindow` posts `PostQuitMessage(0)` -> exit
    fn on_app_message(&mut self, hwnd: HWND, msg: u32) {
        match msg {
            WM_APP_START_DIALOG => {
                if let Some(address_bar) = self.address_bar.clone() {
                    address_bar.show();
                }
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
        // Fallback cleanup: under normal exit, WM_APP_START_DIALOG already took the address bar.
        // This is just a safety net in case the window gets forcefully killed from outside.
        self.address_bar.take();
    }
}

fn run() -> Result<()> {
    // 1. Install process-wide classic appearance and menu hooks
    let _hooks = HookGuard::install()?;

    // 2. Initialize COM with RAII guard
    let _com = ComGuard::new()?;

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
