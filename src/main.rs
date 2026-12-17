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
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_BUSY, FALSE, HWND, LPARAM, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_F5, VK_MENU, VK_SHIFT, VK_W,
};
use windows::Win32::UI::Shell::{IShellItem, SICHINT_CANONICAL};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetClientRect, MSG, PostMessageW, SHOW_WINDOW_CMD, ShowWindow, WM_APP, WM_CLOSE,
    WM_KEYDOWN,
};
use windows::core::{AgileReference, BOOL, Result};

const WM_APP_EVENT: u32 = WM_APP + 3;
const BACKSPACE_COOLDOWN: Duration = Duration::from_millis(180);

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

/// Main application controller holding window and shell state.
#[derive(Default)]
pub struct AppController {
    shell_browser: Option<ShellBrowser>,
    address_bar: Option<AddressBar>,
    events: Option<EventQueue>,
    current_folder: Option<IShellItem>,
    pending_browse: Option<IShellItem>,
    ignore_next_browse_echo: Option<IShellItem>,
    last_backspace_at: Cell<Option<Instant>>,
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
        if is_navigating {
            return;
        }
        if let Some(pending) = self.pending_browse.take() {
            self.browse_or_defer(hwnd, pending);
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

        let shell_browser_events = events.clone();
        let shell_browser_failed_events = events.clone();
        let shell_browser = ShellBrowser::new(
            hwnd,
            &client_rect,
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
        )?;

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
        self.ignore_next_browse_echo = Some(initial_folder.clone());
        self.current_folder = Some(initial_folder);

        Ok(())
    }

    fn on_size(&mut self, _hwnd: HWND, width: i32, height: i32) {
        self.layout(width, height);
    }

    fn on_close(&mut self, _hwnd: HWND) -> bool {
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
            WM_APP_LAYOUT => {
                // Restore saved placement on the first layout pass while still hidden so
                // controls can be laid out at the restored size before the window appears.
                let initial_show_cmd = (!self.shown).then(|| restore_window_placement(hwnd));

                // Layout controls while the window is still hidden.
                //
                // NOTE: Do NOT remove this: even though ShowWindow triggers a WM_SIZE anyway,
                // doing it early here prevents the UI from visibly flashing on startup!
                let mut rect = RECT::default();
                if unsafe { GetClientRect(hwnd, &raw mut rect) }.is_ok() {
                    self.layout(rect.right - rect.left, rect.bottom - rect.top);
                }

                if let Some(show_cmd) = initial_show_cmd {
                    self.shown = true;
                    reveal_window(hwnd, show_cmd);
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
                // # Throttle Backspace repeat-rate
                //
                // Holding down the key triggers rapid auto-repeat keystrokes every ~30ms.
                // Check if (now - last_press >= 180ms) or first press:
                // - If < 180ms: drop the key to prevent leaping back multiple history levels at once.
                // - If >= 180ms: record timestamp and trigger back navigation.
                let now = Instant::now();
                let cooldown_ok = self
                    .last_backspace_at
                    .get()
                    .is_none_or(|prev| now.duration_since(prev) >= BACKSPACE_COOLDOWN);
                if cooldown_ok
                    && !shell_browser.is_navigating()
                    && let Some(address_bar) = self.address_bar.as_ref()
                {
                    self.last_backspace_at.set(Some(now));
                    address_bar.go_back();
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
fn reveal_window(hwnd: HWND, show_cmd: SHOW_WINDOW_CMD) {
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
