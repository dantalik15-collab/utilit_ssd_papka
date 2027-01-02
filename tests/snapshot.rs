use folder_meter::{
    Size,
    scan::Reading,
    snapshot::{Builder, MAX_FOLDERS},
};
fn rows(n: u128, m: u128) -> [Reading; 3] {
    [n, m, 0].map(|bytes| Reading {
        size: Size::Complete(bytes),
        ..Reading::default()
    })
}
fn name(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[test]
fn interleaved_branches_keep_separate_totals_and_back_positions() {
    let mut b = Builder::lab();
    let a = b.enter(1, &name("Каталог 📁")).unwrap();
    let other = b.enter(2, &name("Каталог 📁")).unwrap();
    let sub = b.enter(a, &name("sub")).unwrap();
    let empty = b.enter(1, &name("empty")).unwrap();
    for (id, n) in [(1, 100), (sub, 400), (other, 20), (a, 30)] {
        b.add_file(id, n).unwrap();
    }
    let s = b.finish(rows(530, 20)).unwrap();
    let f = s.folders();
    assert_eq!(f[0].total(), 550);
    assert_eq!(f[1].children(), [a, empty]);
    assert_eq!(f[1].direct(), 100);
    assert_eq!(f[a].name(), "Каталог 📁");
    assert_eq!(f[a].total(), 430);
    assert_eq!(f[sub].parent(), Some((a, 0)));
    assert_eq!(f[empty].parent(), Some((1, 1)));
    assert_eq!(f[empty].total(), 0);
    assert!(f[0].parent().is_none());
}
#[test]
fn no_partial_inconsistent_or_skipped_report() {
    assert!(Builder::lab().finish(rows(1, 0)).is_err());
    let mut r = rows(0, 0);
    r[1].skipped = 1;
    assert!(Builder::lab().finish(r).is_err());
    for state in [Size::Partial(0), Size::Changed, Size::Limited, Size::Denied] {
        let mut r = rows(0, 0);
        r[0].size = state;
        assert!(Builder::lab().finish(r).is_err());
    }
}
#[test]
fn bounded_names_and_membership() {
    let mut b = Builder::lab();
    assert!(b.add_file(0, 100).is_err());
    assert!(b.enter(55, &name("no parent")).is_err());
    for bad in [
        vec![0xd800],
        name("control\n"),
        name("ab\u{202e}cd"),
        vec![97; 256],
        vec![],
    ] {
        assert!(b.enter(1, &bad).is_err());
    }
    for i in 3..MAX_FOLDERS {
        b.enter(2, &name(&i.to_string())).unwrap();
    }
    assert!(b.enter(2, &name("excess")).is_err());
    let snapshot = b.finish(rows(0, 0)).unwrap();
    assert_eq!(snapshot.folders().len(), MAX_FOLDERS + 1);
}

#[test]
fn summary_validates_local_sums_even_when_another_root_is_denied() {
    use folder_meter::snapshot::Outcome;
    let mut r = rows(0, 0);
    r[0] = Reading {
        size: Size::Partial(0),
        visited: 2,
        skipped: 2,
        denied: 1,
        hard_links: 0,
    };
    r[1].size = Size::Denied;
    assert!(matches!(
        Builder::lab().finish_report(r),
        Ok(Outcome::Summary(_))
    ));
    r[0].size = Size::Partial(25);
    assert!(Builder::lab().finish_report(r).is_err());
    r[0].size = Size::Partial(0);
    r[2].size = Size::Complete(1);
    assert!(Builder::lab().finish_report(r).is_err());
    r[2].size = Size::Complete(0);
    r[0].denied = u32::MAX;
    assert!(Builder::lab().finish_report(r).is_err());
}

#[test]
fn subtree_counts_distinguish_zero_allocation_from_empty_folders() {
    let mut b = Builder::lab();
    let deep = b.enter(1, &name("sub")).unwrap();
    let empty = b.enter(deep, &name("empty")).unwrap();
    for (id, bytes) in [(deep, 0), (2, 0), (deep, 0), (1, 4096)] {
        b.add_file(id, bytes).unwrap();
    }
    let snapshot = b.finish(rows(4096, 0)).unwrap();
    let f = snapshot.folders();
    assert_eq!(
        (f[0].files(), f[1].files(), f[2].files(), f[3].files()),
        (4, 3, 1, 0)
    );
    assert_eq!((f[deep].total(), f[deep].files()), (0, 2));
    assert_eq!((f[empty].total(), f[empty].files()), (0, 0));
}

#[test]
fn child_bars_use_all_pages_and_exclude_direct_files() {
    let mut b = Builder::lab();
    b.add_file(1, 50_000).unwrap();
    for (i, n) in [0, 1, 2, 3, 4].into_iter().enumerate() {
        let child = b.enter(1, &[65 + i as u16]).unwrap();
        let nested = b.enter(child, &[90]).unwrap();
        b.add_file(nested, n).unwrap();
    }
    let s = b.finish(rows(50_010, 0)).unwrap();
    for (slot, expected) in [0, 11, 22, 34, 45].into_iter().enumerate() {
        let bar = s.child_bar(1, slot, 112).unwrap();
        assert_eq!(bar.pixels, expected);
        assert!(!bar.approximate);
    }
    assert_eq!(s.child_bar(0, 0, 112).unwrap().pixels, 112);
    assert!(s.child_bar(1, 5, 112).is_none());
    assert!(s.child_bar(usize::MAX, 0, 112).is_none());
    assert_eq!(
        Builder::lab()
            .finish(rows(0, 0))
            .unwrap()
            .child_bar(0, 2, 112)
            .unwrap()
            .pixels,
        0
    );
}

#[test]
fn repeated_names_keep_independent_depth_and_totals_on_return() {
    let mut b = Builder::lab();
    let mut parent = 2;
    let mut path = vec![0, 2];
    for depth in 1..=20 {
        let dirs = folder_meter::binding::NAMES.map(|s| b.enter(parent, &name(s)).unwrap());
        if depth == 1 {
            b.add_file(dirs[2], 131_072).unwrap();
        }
        parent = dirs[1];
        path.push(parent);
    }
    let snapshot = b.finish(rows(0, 131_072)).unwrap();
    let folders = snapshot.folders();
    assert_eq!(folders[0].depth(), 0);
    for (depth, &id) in path.iter().enumerate().skip(1).rev() {
        let node = &folders[id];
        assert_eq!(node.depth() as usize, depth);
        assert_eq!(node.name(), "FM-Dis");
        assert_eq!(node.parent(), Some((path[depth - 1], 1)));
        assert_eq!(node.total(), if depth == 1 { 131_072 } else { 0 });
    }
    assert_eq!(snapshot.child_bar(2, 2, 112).unwrap().pixels, 112);
}

#[test]
fn link_names_propagate_to_ancestors_but_not_to_live_indicators() {
    use folder_meter::lab::{IndicatorSource, LabLevel};
    let mut b = Builder::lab();
    let inner = b.enter(1, &name("sub")).unwrap();
    b.add_hard_link(inner, 4096).unwrap();
    b.add_hard_link(1, 4096).unwrap();
    b.add_file(2, 8192).unwrap();
    let mut r = rows(8192, 8192);
    r[0].visited = 3;
    r[0].hard_links = 2;
    r[1].visited = 1;
    let snapshot = b.finish(r).unwrap();
    let f = snapshot.folders();
    assert_eq!(
        (f[0].files(), f[0].hard_links(), f[0].total()),
        (3, 2, 16384)
    );
    assert_eq!(
        (f[1].hard_links(), f[inner].hard_links(), f[2].hard_links()),
        (2, 1, 0)
    );
    assert_eq!(snapshot.child_bar(0, 0, 100).unwrap().pixels, 50);
    assert!(
        IndicatorSource::Snapshot(LabLevel::ROOT, &snapshot)
            .bind(LabLevel::ROOT)
            .is_err()
    );
    assert!(IndicatorSource::Roots(&r).bind(LabLevel::ROOT).is_err());
}

#[test]
fn link_counts_must_match_even_for_resident_or_partial_files() {
    for (count, visited, ok) in [(0, 2, false), (1, 1, false), (1, 2, true), (2, 3, false)] {
        let mut b = Builder::lab();
        b.add_hard_link(1, 0).unwrap();
        let mut r = rows(0, 0);
        r[0] = Reading {
            size: Size::Partial(0),
            visited,
            skipped: 1,
            denied: 1,
            hard_links: count,
        };
        assert_eq!(b.finish_report(r).is_ok(), ok);
    }
}
