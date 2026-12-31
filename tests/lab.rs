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

fn measured_tree(names: &[&str], depth: u8) -> folder_meter::snapshot::Snapshot {
    use folder_meter::{Size, scan::Reading, snapshot::Builder};
    let mut b = Builder::lab();
    let mut parent = 2;
    let mut bytes = 0;
    for i in 1..=depth {
        let mut next = None;
        for &name in names {
            let id = b
                .enter(parent, &name.encode_utf16().collect::<Vec<_>>())
                .unwrap();
            if name == NAMES[1] {
                next = Some(id);
            }
            if name == NAMES[2] {
                b.add_file(id, u64::from(i)).unwrap();
                bytes += u128::from(i);
            }
        }
        if i < depth {
            parent = next.unwrap();
        }
    }
    b.finish([0, bytes, 0].map(|n| Reading {
        size: Size::Complete(n),
        ..Reading::default()
    }))
    .unwrap()
}

#[test]
fn resolve_each_parent_in_memory_without_using_enumeration_order() {
    let snapshot = measured_tree(&[NAMES[2], NAMES[0], NAMES[1]], LAST_LEVEL);
    for depth in 0..=LAST_LEVEL {
        let level = LabLevel::new(depth).unwrap();
        let (parent, ids) = level.resolve(&snapshot).unwrap();
        let folders = snapshot.folders();
        assert_eq!(folders[parent].depth(), u32::from(depth));
        assert_eq!(ids.map(|id| folders[id].name()), NAMES);
        assert!(
            ids.iter()
                .all(|&id| folders[id].parent().unwrap().0 == parent)
        );
        assert_eq!(folders[ids[2]].total(), u128::from(depth));
    }
}

#[test]
fn nested_view_rejects_missing_extra_duplicate_and_lookalike_siblings() {
    let level = LabLevel::new(1).unwrap();
    for names in [
        &NAMES[..2],
        &["FM-Codex", "FM-Dis", "FM-DXF", "extra"],
        &["FM-Codex", "FM-Dis", "FM-Dis"],
        &["FM-Codex", "FM-Dis", "fm-dxf"],
        &["FM-Codex", "FM-Dis", "FM-DXF "],
    ] {
        let snapshot = measured_tree(names, 1);
        assert!(level.resolve(&snapshot).is_err());
        assert!(LabLevel::ROOT.resolve(&snapshot).is_ok());
    }
    assert!(
        LabLevel::new(2)
            .unwrap()
            .resolve(&measured_tree(&NAMES, 1))
            .is_err()
    );
}
