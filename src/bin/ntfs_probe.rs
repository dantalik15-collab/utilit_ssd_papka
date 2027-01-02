//! Opt-in isolated test volume only. No path arguments or automatic work.
#[cfg(windows)]
#[path = "../windows/common.rs"]
mod common;
#[cfg(windows)]
#[path = "../windows/demo.rs"]
mod demo;
#[cfg(windows)]
#[path = "../windows/instance.rs"]
mod instance;
#[cfg(windows)]
#[path = "../windows/ntfs.rs"]
mod ntfs;
#[cfg(windows)]
#[path = "../windows/volume.rs"]
mod volume;

// Measured bytes reach the Explorer rasterizer only in off-screen tests.
#[cfg(all(test, windows))]
#[path = "../windows/helper.rs"]
mod helper;
#[cfg(all(test, windows))]
#[path = "../windows/raster.rs"]
mod raster;
#[cfg(all(test, windows))]
#[path = "../windows/ui_probe.rs"]
mod ui_probe;

#[cfg(any(windows, test))]
fn report_level(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<folder_meter::lab::LabLevel> {
    if args.next()? != "--report-d" {
        return None;
    }
    folder_meter::lab::LabLevel::from_args(args)
}

#[cfg(any(windows, test))]
fn tree_mode(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<bool> {
    if args.next()? != "--tree-d" {
        return None;
    }
    match args.next() {
        None => Some(false),
        Some(flag) if flag == "--check-cache" && args.next().is_none() => Some(true),
        _ => None,
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let flag = |name: &str| {
        std::env::args_os()
            .skip(1)
            .eq([std::ffi::OsString::from(name)])
    };
    let branches = flag("--check-branches-d");
    let check = branches || flag("--check-d");
    let report = report_level(std::env::args_os().skip(1));
    let tree = tree_mode(std::env::args_os().skip(1));
    if !check && report.is_none() && tree.is_none() && !flag("--lab-d") {
        eprintln!(
            "Lab only. Read README.md before using --check-d, --check-branches-d, --lab-d, --tree-d [--check-cache] or --report-d [--depth 0..20]."
        );
        return std::process::ExitCode::FAILURE;
    }
    if let Err(reason) = instance::enter(folder_meter::lab::recovery::Role::Scanner) {
        eprintln!("STOP: {reason}.");
        return std::process::ExitCode::FAILURE;
    }
    if check {
        use ntfs::cloud::Outcome;
        match common::bounded(move || ntfs::cloud::diagnose(branches)) {
            Ok(Outcome::NoRoot) => {
                let count = if branches { 4 } else { 1 };
                println!(
                    "ERROR_NOT_A_CLOUD_SYNC_ROOT. Проверено каталогов: {count}. Содержимое ветвей не проверялось. Это не разрешение на обход."
                );
                return std::process::ExitCode::SUCCESS;
            }
            Ok(Outcome::SyncRoot(name)) => eprintln!("STOP: {name}. Обнаружена синхронизация."),
            Ok(Outcome::Unknown(name, hr)) => eprintln!(
                "STOP: {name}. Статус синхронизации неизвестен. Cloud Files HRESULT 0x{hr:08X}"
            ),
            Err(reason) => eprintln!("STOP: {reason}. Источник не подтверждён."),
        }
        return std::process::ExitCode::FAILURE;
    }
    if report.is_some() || tree.is_some() {
        println!("Тестовый снимок D:\\FolderMeterLab. До завершения данные предварительные.");
        let result = if let Some(level) = report {
            demo::run(Some((ntfs::tree::report, level)))
                .map_err(|_| "отчёт остановлен или недоступен")
        } else {
            common::with_timeout(move || ntfs::tree::measure(tree == Some(true)), 15)
        };
        return match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}. Снимок недействителен.");
                std::process::ExitCode::FAILURE
            }
        };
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

#[test]
fn depth_is_only_a_report_option() {
    let parse =
        |s: &str| report_level(s.split_ascii_whitespace().map(Into::into)).map(|l| l.depth());
    assert_eq!(parse("--report-d"), Some(0));
    for n in 0..=20 {
        assert_eq!(parse(&format!("--report-d --depth {n}")), Some(n));
    }
    for invalid in [
        "--tree-d --depth 1",
        "--check-d --depth 1",
        "--check-branches-d --depth 1",
        "--lab-d --depth 1",
        "--report-d --depth 21",
        "--report-d --depth 01",
        "--report-d --depth -1",
        "--report-d --depth",
        "--report-d --depth 1 extra",
        r"--report-d D:\data",
    ] {
        assert_eq!(parse(invalid), None);
    }
}

#[test]
fn cache_check_requires_an_explicit_text_report() {
    let parse = |s: &str| tree_mode(s.split_ascii_whitespace().map(Into::into));
    assert_eq!(parse("--tree-d"), Some(false));
    assert_eq!(parse("--tree-d --check-cache"), Some(true));
    for args in [
        "--check-cache",
        "--check-cache --tree-d",
        "--report-d --check-cache",
        "--tree-d --check-cache --check-cache",
        "--tree-d --check-cache --depth 0",
        "--tree-d --depth 1",
        r"--tree-d --check-cache D:\data",
    ] {
        assert_eq!(parse(args), None);
        assert!(report_level(args.split_ascii_whitespace().map(Into::into)).is_none());
    }
}
