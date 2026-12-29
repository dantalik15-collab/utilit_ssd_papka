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

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let flag = |name: &str| {
        std::env::args_os()
            .skip(1)
            .eq([std::ffi::OsString::from(name)])
    };
    let report = flag("--report-d");
    if report || flag("--tree-d") {
        println!("Тестовый снимок D:\\FolderMeterLab. До завершения данные предварительные.");
        return match common::with_timeout(ntfs::tree::measure, 15) {
            Ok(rows) if report => {
                let mut bytes = [0; 3];
                for (i, row) in rows.iter().enumerate() {
                    let folder_meter::Size::Complete(size) = row.size else {
                        eprintln!("Нет полной суммы для всех папок. Сравнение отключено.");
                        return std::process::ExitCode::FAILURE;
                    };
                    bytes[i] = size;
                }
                // The worker has already closed the directory handles and watch.
                if demo::run(Some(bytes)).is_ok() {
                    std::process::ExitCode::SUCCESS
                } else {
                    eprintln!("Не удалось открыть окно отчёта.");
                    std::process::ExitCode::FAILURE
                }
            }
            Ok(_) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}. Снимок недействителен.");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if !flag("--lab-d") {
        eprintln!("Lab only. Read README.md before using --lab-d, --tree-d or --report-d.");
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
