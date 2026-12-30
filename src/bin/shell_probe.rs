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
#[path = "../windows/layer.rs"]
mod layer;
#[cfg(windows)]
#[path = "../windows/overlay.rs"]
mod overlay;
#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    let theme = match (
        args.next().as_deref().and_then(std::ffi::OsStr::to_str),
        args.next(),
    ) {
        (Some("--lab"), None) => None,
        (Some("--overlay-light"), None) => Some(true),
        (Some("--overlay-dark"), None) => Some(false),
        _ => {
            eprintln!(
                "Lab only. Read LAB.ru.md before using --lab, --overlay-dark or --overlay-light."
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    if theme.is_some() {
        println!("Simulated values only. Clear selection and move the pointer off the rows.");
    }
    println!("Switch to FolderMeterLab in Explorer within 5 seconds.");
    std::thread::sleep(std::time::Duration::from_secs(5));
    if let Some(light) = theme {
        return match overlay::run(light) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match common::bounded(explorer::measure) {
        Ok((cells, elapsed)) => {
            println!(
                "LAB_BINDING captures=2 runtime_ids=verified elapsed_us={}",
                elapsed.as_micros()
            );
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
