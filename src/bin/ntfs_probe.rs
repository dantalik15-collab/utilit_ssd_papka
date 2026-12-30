//! Opt-in isolated test volume only. No path arguments or automatic work.
#[cfg(windows)]
#[path = "../windows/common.rs"]
mod common;
#[cfg(windows)]
#[path = "../windows/demo.rs"]
mod demo;
#[cfg(windows)]
#[path = "../windows/ntfs.rs"]
mod ntfs;
#[cfg(windows)]
#[path = "../windows/volume.rs"]
mod volume;

// Measured bytes reach the Explorer rasterizer only in off-screen tests.
#[cfg(all(test, windows))]
#[path = "../windows/raster.rs"]
mod raster;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let flag = |name: &str| {
        std::env::args_os()
            .skip(1)
            .eq([std::ffi::OsString::from(name)])
    };
    if flag("--check-d") {
        return match common::bounded(ntfs::cloud::diagnose) {
            Ok(()) => {
                println!(
                    "Получен ERROR_NOT_A_CLOUD_SYNC_ROOT для FolderMeterLab. Вложенные папки не проверялись."
                );
                std::process::ExitCode::SUCCESS
            }
            Err(reason) => {
                eprintln!("STOP: {reason}. Источник не подтверждён. Обход не запускался.");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let report = flag("--report-d");
    if report || flag("--tree-d") {
        println!("Тестовый снимок D:\\FolderMeterLab. До завершения данные предварительные.");
        let result = if report {
            common::ordinary_user().and_then(|()| {
                demo::run(Some(ntfs::tree::report)).map_err(|_| "отчёт остановлен или недоступен")
            })
        } else {
            common::with_timeout(ntfs::tree::measure, 15)
        };
        return match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}. Снимок недействителен.");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if !flag("--lab-d") {
        eprintln!(
            "Lab only. Read README.md before using --check-d, --lab-d, --tree-d or --report-d."
        );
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
