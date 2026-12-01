//! Explorer Lite - A lightweight file manager for Windows.

pub mod core;
pub mod shell;
pub mod ui;

use crate::core::com::ComGuard;
use crate::shell::browser::ShellBrowser;
use crate::ui::window::{MainWindow, WindowHandler};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Shell::SHCreateItemFromParsingName;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SW_SHOW, ShowWindow};
use windows::core::{Result, w};

/// Main application controller holding window and shell state.
#[derive(Default)]
pub struct AppController {
    shell_browser: Option<ShellBrowser>,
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
}

impl WindowHandler for AppController {
    fn on_create(&mut self, hwnd: HWND) -> Result<()> {
        let mut client_rect = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &raw mut client_rect) };

        let shell_browser = ShellBrowser::new(hwnd, &client_rect, |_item| {})?;

        let initial_folder = unsafe { SHCreateItemFromParsingName(w!("C:\\"), None)? };
        shell_browser.browse_to_item(&initial_folder)?;

        self.shell_browser = Some(shell_browser);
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
