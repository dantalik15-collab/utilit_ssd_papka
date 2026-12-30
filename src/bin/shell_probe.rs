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
#[cfg(any(windows, test))]
fn parse(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<(Option<bool>, folder_meter::lab::LabLevel)> {
    use folder_meter::lab::LabLevel;
    let theme = match args.next()?.to_str()? {
        "--lab" => None,
        "--overlay-light" => Some(true),
        "--overlay-dark" => Some(false),
        _ => return None,
    };
    let level = match args.next() {
        None => LabLevel::ROOT,
        Some(flag) if flag == "--depth" => {
            let number = args.next()?;
            let digits = number.to_str()?;
            if !(1..=2).contains(&digits.len())
                || !digits.bytes().all(|c| c.is_ascii_digit())
                || (digits.len() == 2 && digits.starts_with('0'))
                || args.next().is_some()
            {
                return None;
            }
            LabLevel::new(digits.parse().ok()?).ok()?
        }
        _ => return None,
    };
    Some((theme, level))
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let Some((theme, level)) = parse(std::env::args_os().skip(1)) else {
        eprintln!(
            "Lab only. Use --lab, --overlay-dark or --overlay-light with optional --depth 0..20."
        );
        return std::process::ExitCode::FAILURE;
    };
    if theme.is_some() {
        println!("Simulated values only. Clear selection and move the pointer off the rows.");
    }
    println!(
        "Switch to FolderMeterLab at depth {} in Explorer within 5 seconds.",
        level.depth()
    );
    std::thread::sleep(std::time::Duration::from_secs(5));
    if let Some(light) = theme {
        return match overlay::run(light, level) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match common::bounded(move || explorer::measure(level)) {
        Ok((cells, elapsed)) => {
            println!(
                "LAB_BINDING captures=2 runtime_ids=verified elapsed_us={} depth={}",
                elapsed.as_micros(),
                level.depth()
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
#[cfg(test)]
mod tests {
    use super::*;
    fn args(s: &str) -> Option<(Option<bool>, u8)> {
        parse(s.split_ascii_whitespace().map(Into::into)).map(|(mode, level)| (mode, level.depth()))
    }
    #[test]
    fn only_a_bounded_level_is_accepted() {
        assert_eq!(args("--lab"), Some((None, 0)));
        assert_eq!(args("--overlay-dark --depth 0"), Some((Some(false), 0)));
        assert_eq!(args("--overlay-light --depth 20"), Some((Some(true), 20)));
        for s in [
            "",
            "--depth 1",
            "--lab --depth",
            "--lab --depth 00",
            "--lab --depth 01",
            "--lab --depth +1",
            "--lab --depth -1",
            "--lab --depth 21",
            "--lab --depth 1 extra",
            r"--lab --depth D:\",
            r"--overlay-dark D:\",
            "--lab --depth 2 --depth 3",
            "--lab --overlay-light",
        ] {
            assert_eq!(args(s), None, "{s}");
        }
    }
}
