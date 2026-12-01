//! Explorer Lite - A lightweight, modern Windows Shell explorer.

pub mod core;

use crate::core::com::ComGuard;
use windows::core::Result;

fn run() -> Result<()> {
    // Initialize COM with RAII guard
    let _com = ComGuard::new()?;

    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    if let Err(err) = run() {
        log::error!("Application exited with fatal error: {err:?}");
        std::process::exit(1);
    }
}
