//! Diagnostics only. An accessibility name cannot establish filesystem identity.
#[cfg(windows)]
#[path = "../windows/common.rs"]
mod common;
#[cfg(windows)]
#[path = "../windows/explorer.rs"]
mod explorer;
#[cfg(windows)]
#[path = "../windows/instance.rs"]
mod instance;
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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Lab,
    Trial(Trial),
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Trial {
    CheckView,
    Show { light: bool },
}

#[cfg(any(windows, test))]
fn parse(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<(Mode, folder_meter::lab::LabLevel)> {
    use folder_meter::lab::LabLevel;
    let mode = match args.next()?.to_str()? {
        "--lab" => Mode::Lab,
        "--check-view" => Mode::Trial(Trial::CheckView),
        "--overlay-light" => Mode::Trial(Trial::Show { light: true }),
        "--overlay-dark" => Mode::Trial(Trial::Show { light: false }),
        _ => return None,
    };
    let level = LabLevel::from_args(args)?;
    Some((mode, level))
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let Some((mode, level)) = parse(std::env::args_os().skip(1)) else {
        eprintln!(
            "Lab only. Use --lab, --check-view, --overlay-dark or --overlay-light with optional --depth 0..20."
        );
        return std::process::ExitCode::FAILURE;
    };
    if let Err(reason) = instance::enter(folder_meter::lab::recovery::Role::Shell) {
        eprintln!("STOP: {reason}.");
        return std::process::ExitCode::FAILURE;
    }
    if mode == Mode::Trial(Trial::CheckView) {
        println!("Hidden check only. Clear selection and move the pointer off the rows.");
    } else if mode != Mode::Lab {
        println!("Simulated values only. Clear selection and move the pointer off the rows.");
    }
    println!(
        "Switch to FolderMeterLab at depth {} in Explorer within 5 seconds.",
        level.depth()
    );
    std::thread::sleep(std::time::Duration::from_secs(5));
    if let Mode::Trial(trial) = mode {
        return match overlay::run(trial, level) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(reason) => {
                eprintln!("STOP: {reason}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match common::bounded(move || explorer::measure(level)) {
        Ok(result) => {
            println!(
                "LAB_BINDING captures=2 runtime_ids=verified elapsed_us={} depth={} uia_searches={} uia_search_us={}",
                result.elapsed.as_micros(),
                level.depth(),
                result.searches,
                result.search_time.as_micros()
            );
            for (name, cell) in explorer::NAMES.iter().zip(result.cells) {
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
    fn args(s: &str) -> Option<(Mode, u8)> {
        parse(s.split_ascii_whitespace().map(Into::into)).map(|(mode, level)| (mode, level.depth()))
    }
    #[test]
    fn hidden_check_is_exclusive_and_accepts_only_lab_levels() {
        let check = Mode::Trial(Trial::CheckView);
        assert_eq!(args("--check-view"), Some((check, 0)));
        for depth in 0..=20 {
            assert_eq!(
                args(&format!("--check-view --depth {depth}")),
                Some((check, depth))
            );
        }
        for extra in [
            "--lab",
            "--overlay-light",
            "--overlay-dark",
            "--check-view",
            "--depth 21",
            "--depth 3 extra",
            r"D:\",
        ] {
            assert_eq!(args(&format!("--check-view {extra}")), None);
            assert_eq!(args(&format!("{extra} --check-view")), None);
        }
    }

    #[test]
    fn only_a_bounded_level_is_accepted() {
        assert_eq!(args("--lab"), Some((Mode::Lab, 0)));
        assert_eq!(
            args("--overlay-dark --depth 0"),
            Some((Mode::Trial(Trial::Show { light: false }), 0))
        );
        assert_eq!(
            args("--overlay-light --depth 20"),
            Some((Mode::Trial(Trial::Show { light: true }), 20))
        );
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
