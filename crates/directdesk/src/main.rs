#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod backend;
mod desktop;
mod devices;
mod diagnostics;
mod drop_zone;
mod incoming;
mod lan;
mod settings;
mod theme;

use engine::core_main::{core_main, CoreMainAction};
use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = engine::platform::handle_service_control() {
        return code;
    }
    let result = match core_main() {
        Some(CoreMainAction::StartUi(_)) => app::run(),
        Some(CoreMainAction::ExitFailure(_)) => Err(anyhow::anyhow!("Command failed")),
        None => Ok(()),
    };
    engine::native::shutdown();
    engine::common::global_clean();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("DirectDesk: {error}");
            ExitCode::FAILURE
        }
    }
}
