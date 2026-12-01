//! Explorer Lite - A lightweight file manager for Windows.

pub mod core;
pub mod ui;

use crate::core::com::ComGuard;
use crate::ui::window::{MainWindow, WindowHandler};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOW, ShowWindow};
use windows::core::Result;

/// Main application controller holding window state.
#[derive(Default)]
pub struct AppController;

impl WindowHandler for AppController {}

fn run() -> Result<()> {
    // 1. Initialize COM with RAII guard
    let _com = ComGuard::new()?;

    // 2. Create the main application window with safe state binding
    let controller = AppController;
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
