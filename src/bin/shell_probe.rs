//! Diagnostics only. An accessibility name cannot establish filesystem identity.
#[cfg(windows)]
#[path = "../windows/common.rs"]
mod common;
#[cfg(windows)]
#[path = "../windows/explorer.rs"]
mod explorer;
#[cfg(windows)]
#[path = "../windows/shell.rs"]
mod shell;
#[cfg(windows)]
#[path = "../windows/volume.rs"]
mod volume;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if !std::env::args_os()
        .skip(1)
        .eq(["--lab"].map(std::ffi::OsString::from))
    {
        eprintln!("Lab only. Read README.md before using --lab.");
        return std::process::ExitCode::FAILURE;
    }
    println!("Switch to FolderMeterLab in Explorer within 5 seconds.");
    std::thread::sleep(std::time::Duration::from_secs(5));
    match common::bounded(explorer::measure) {
        Ok(cells) => {
            for (name, cell) in explorer::NAMES.iter().zip(cells) {
                println!(
                    "{name}: x={}..{}, y={}..{}",
                    cell.left, cell.right, cell.top, cell.bottom
                );
            }
            std::process::ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("STOP: {reason}");
            std::process::ExitCode::FAILURE
        }
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Requires Windows 11 x64.");
}
