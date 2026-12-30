use folder_meter::binding::NAMES;
use folder_meter::lab::{LAST_LEVEL, LabLevel};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[test]
fn only_the_exact_folder_and_three_immediate_children_match() {
    for expected in 0..=LAST_LEVEL {
        let level = LabLevel::new(expected).unwrap();
        for actual in 0..=LAST_LEVEL + 1 {
            let path = format!(r"D:\FolderMeterLab{}", r"\FM-Dis".repeat(actual as usize));
            let url = format!(
                "file:///D:/FolderMeterLab{}",
                "/FM-Dis".repeat(actual as usize)
            );
            assert_eq!(level.parent_matches(&path), actual == expected);
            assert_eq!(level.url_matches(&wide(&url)), actual == expected);
            for (slot, name) in NAMES.into_iter().enumerate() {
                let child = format!(r"{path}\{name}");
                assert_eq!(
                    level.child_slot(&child).ok(),
                    (actual == expected).then_some(slot)
                );
            }
        }
        let title = if expected == 0 {
            "FolderMeterLab"
        } else {
            "FM-Dis"
        };
        for suffix in ["", " - Проводник", " - File Explorer"] {
            assert!(level.title_matches(&format!("{title}{suffix}")));
        }
        assert!(!level.title_matches("FM-Dis (1)"));
        assert!(!level.title_matches("FM-Dis - Проводник - File Explorer"));
    }
    assert!(LabLevel::new(LAST_LEVEL + 1).is_err());
    assert!(LabLevel::new(u8::MAX).is_err());
}

#[test]
fn lookalikes_network_aliases_and_indirect_paths_never_match() {
    let level = LabLevel::new(1).unwrap();
    for invalid in [
        r"D:\FolderMeterLab\FM-Dis.",
        r"D:\FolderMeterLab\FM-Dis ",
        r"D:\FolderMeterLab\\FM-Dis",
        r"D:\FolderMeterLab\FM-Dis\.",
        r"D:\FolderMeterLab\FM-Codex\..\FM-Dis",
        r"D:\FolderMeterLab\fm-dis",
        r"D:\FolderMeterLab\FM-Dis:stream",
        r"\\?\D:\FolderMeterLab\FM-Dis",
        r"\\host\D$\FolderMeterLab\FM-Dis",
        r"E:\FolderMeterLab\FM-Dis",
    ] {
        assert!(!level.parent_matches(invalid));
        assert!(level.child_slot(&format!(r"{invalid}\FM-Codex")).is_err());
    }
    for bad in [
        "file://host/D:/FolderMeterLab/FM-Dis",
        "file:///D:/FolderMeterLab/FM-Dis/",
        "file:///D:/FolderMeterLab/%46M-Dis",
        "file:///D:/FolderMeterLab/FM-Dis\0",
        "file:///D:/FolderMeterLab/FM-Dis?x",
        "file:///D:/FolderMeterLab/../FM-Dis",
    ] {
        assert!(!level.url_matches(&wide(bad)));
    }
    for leaf in [
        "",
        ".",
        "..",
        "fm-Codex",
        "FM-Codex.exe",
        "FM-DXF\0",
        r"FM-DXF\FM-Codex",
    ] {
        assert!(
            level
                .child_slot(&format!(r"D:\FolderMeterLab\FM-Dis\{leaf}"))
                .is_err()
        );
    }
}

#[test]
fn synthetic_values_follow_the_parent_and_move_the_zero_bar() {
    let mut previous = LabLevel::ROOT.examples();
    assert_eq!(previous, [8 << 30, 2 << 30, 0]);
    for depth in 1..=LAST_LEVEL {
        let current = LabLevel::new(depth).unwrap().examples();
        assert_eq!(current.iter().sum::<u128>(), previous[1]);
        assert_eq!(current[1], 1u128 << (31 - depth));
        assert_eq!(
            current.iter().position(|&n| n == 0),
            Some(if depth % 2 == 1 { 0 } else { 2 })
        );
        assert_ne!(current, previous);
        previous = current;
    }
    assert_eq!(previous, [2048, 2048, 0]);
}
