#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
#[path = "windows/common.rs"]
#[allow(dead_code)]
mod common;
#[cfg(windows)]
#[path = "windows/demo.rs"]
mod demo;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if common::ordinary_user().is_ok() && demo::run(None).is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("The interactive demo requires Windows 11 x64.");
}
