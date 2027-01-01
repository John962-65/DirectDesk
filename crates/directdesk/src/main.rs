#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod backend;
mod desktop;
mod devices;
mod diagnostics;
mod display;
mod drop_zone;
mod incoming;
mod lan;
mod settings;
mod theme;
#[cfg(target_os = "linux")]
mod virtual_display;

use engine::core_main::{core_main, CoreMainAction};
use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("--virtual-display" | "--check-virtual-display")
    ) {
        if let Err(error) = virtual_display::launch(&std::env::args().skip(1).collect::<Vec<_>>()) {
            eprintln!("DirectDesk: {error}");
        }
        return ExitCode::FAILURE;
    }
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
