//! "Native" file manager for Windows.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod app;
pub mod core;
pub mod shell;
pub mod ui;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    if let Err(err) = app::run() {
        log::error!("Application exited with fatal error: {err:?}");
        std::process::exit(1);
    }
}
