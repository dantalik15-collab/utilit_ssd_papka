//! Opt-in isolated test volume only. No path arguments or automatic work.
#[cfg(windows)]
#[path = "../windows/common.rs"]
mod common;
#[cfg(windows)]
#[path = "../windows/ntfs.rs"]
mod ntfs;
#[cfg(windows)]
#[path = "../windows/volume.rs"]
mod volume;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if std::env::args_os()
        .skip(1)
        .eq(["--tree-d"].map(std::ffi::OsString::from))
    {
        println!("Тестовый снимок D:\\FolderMeterLab. До завершения данные предварительные.");
        return match common::with_timeout(ntfs::tree::measure, 15) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}. Снимок недействителен.");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if !std::env::args_os()
        .skip(1)
        .eq(["--lab-d"].map(std::ffi::OsString::from))
    {
        eprintln!("Lab only. Read README.md before using --lab-d.");
        return std::process::ExitCode::FAILURE;
    }
    match common::bounded(ntfs::sample) {
        Ok(n) => {
            println!("sample.bin / AllocationSize = {n} B");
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
