//! Explorer Lite - A lightweight file manager for Windows.

pub mod core;
pub mod shell;
pub mod ui;

use crate::core::com::ComGuard;
use crate::shell::appearance::WindowAppearance;
use crate::shell::browser::ShellBrowser;
use crate::ui::window::{MainWindow, WindowHandler};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SICHINT_CANONICAL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, PostMessageW, SW_SHOW, ShowWindow, WM_APP,
};
use windows::core::{Result, w};

const WM_APP_EVENT: u32 = WM_APP + 3;

/// High-level UI events routed to `AppController`.
enum AppEvent {
    ShellBrowserNavigated(IShellItem),
}

/// Lightweight single-threaded event queue that wakes the host window via `PostMessageW`.
#[derive(Clone)]
struct EventQueue {
    hwnd: HWND,
    queue: Rc<RefCell<VecDeque<AppEvent>>>,
}

impl EventQueue {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            queue: Rc::new(RefCell::new(VecDeque::new())),
        }
    }

    fn push(&self, event: AppEvent) {
        self.queue.borrow_mut().push_back(event);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_APP_EVENT, WPARAM(0), LPARAM(0));
        }
    }

    fn pop(&self) -> Option<AppEvent> {
        self.queue.borrow_mut().pop_front()
    }
}

/// Main application controller holding window and shell state.
#[derive(Default)]
pub struct AppController {
    shell_browser: Option<ShellBrowser>,
    events: Option<EventQueue>,
    current_folder: Option<IShellItem>,
    appearance: WindowAppearance,
}

impl AppController {
    fn layout(&self, width: i32, height: i32) {
        if let Some(shell_browser) = self.shell_browser.as_ref() {
            let rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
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

    fn drain_events(&mut self, hwnd: HWND) {
        let Some(queue) = self.events.clone() else {
            return;
        };

        while let Some(event) = queue.pop() {
            match event {
                AppEvent::ShellBrowserNavigated(item) => {
                    if self.is_current_folder(&item) {
                        continue;
                    }
                    self.current_folder = Some(item.clone());
                    self.appearance.update(hwnd, &item);
                }
            }
        }
    }
}

impl WindowHandler for AppController {
    fn on_create(&mut self, hwnd: HWND) -> Result<()> {
        let mut client_rect = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &raw mut client_rect) };
        let events = EventQueue::new(hwnd);

        let tx_shell_browser = events.clone();
        let shell_browser = ShellBrowser::new(hwnd, &client_rect, move |item| {
            tx_shell_browser.push(AppEvent::ShellBrowserNavigated(item.clone()));
        })?;

        let initial_folder = unsafe { SHCreateItemFromParsingName(w!("C:\\"), None)? };
        shell_browser.browse_to_item(&initial_folder)?;

        self.appearance.update(hwnd, &initial_folder);
        self.events = Some(events);
        self.shell_browser = Some(shell_browser);
        self.current_folder = Some(initial_folder);
        Ok(())
    }

    fn on_size(&mut self, _hwnd: HWND, width: i32, height: i32) {
        self.layout(width, height);
    }

    fn on_close(&mut self, _hwnd: HWND) -> bool {
        if let Some(mut shell_browser) = self.shell_browser.take() {
            shell_browser.destroy();
        }
        false
    }

    fn on_app_message(&mut self, hwnd: HWND, msg: u32) {
        if msg == WM_APP_EVENT {
            self.drain_events(hwnd);
        }
    }
}

fn run() -> Result<()> {
    // 1. Initialize COM with RAII guard
    let _com = ComGuard::new()?;

    // 2. Create the main application window with safe state binding
    let controller = AppController::default();
    let window = MainWindow::create(controller)?;

    unsafe {
        let _ = ShowWindow(window.hwnd(), SW_SHOW);
        let _ = UpdateWindow(window.hwnd());
    }

    // 3. Run the message pump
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
