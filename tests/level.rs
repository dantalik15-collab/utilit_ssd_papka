use folder_meter::{Bar, Language::*, Level, Size::*, format_bytes};

#[test]
fn units() {
    for (n, s) in [
        (0, "0 Б"),
        (1023, "1023 Б"),
        (1024, "1 КиБ"),
        (1280, "1,3 КиБ"),
        ((1 << 20) - 1, "1 МиБ"),
        (u128::MAX, "302231454903657293676544 ПиБ"),
    ] {
        assert_eq!(format_bytes(n, Ru), s);
    }
    assert_eq!(format_bytes(1280, En), "1.3 KiB");
}

fn level(results: &[folder_meter::Size]) -> Level {
    let mut l = Level::try_new(1, results.len(), 1024).unwrap();
    for (i, &s) in results.iter().enumerate() {
        if s != Pending {
            assert!(l.accept(l.ticket(i).unwrap(), s));
        }
    }
    l
}

#[test]
fn first_number_is_independent_of_the_last_offscreen_folder() {
    let mut l = level(&[Complete(8 << 30), Complete(2 << 30), Pending]);
    assert_eq!(l.size(0), Some(Complete(8 << 30)));
    assert_eq!(l.bar(0, 100), None);
    assert!(l.accept(l.ticket(2).unwrap(), Complete(0)));
    for (i, pixels) in [80, 20, 0].into_iter().enumerate() {
        assert_eq!(
            l.bar(i, 100),
            Some(Bar {
                pixels,
                approximate: false
            })
        );
    }
}
#[test]
fn partial_scale_requires_two_and_no_pending_or_snapshots() {
    for s in [Denied, Partial(2), Failed, Limited, Skipped, Changed] {
        let l = level(&[Complete(5), Complete(5), s]);
        assert_eq!(
            l.bar(0, 15),
            Some(Bar {
                pixels: 8,
                approximate: true
            })
        );
        assert_eq!(l.bar(2, 15), None);
        assert_eq!(level(&[Complete(5), s]).bar(0, 100), None);
    }
    assert_eq!(
        level(&[Complete(5), Complete(5), Snapshot(1)]).bar(0, 15),
        None
    );
}
#[test]
fn stale_and_duplicate() {
    let mut l = level(&[Complete(8), Pending]);
    let t = l.ticket(1).unwrap();
    let fresh = l.invalidate(1).unwrap();
    assert!(!l.accept(t, Complete(1)));
    assert!(l.accept(fresh, Complete(2)));
    assert!(!l.accept(fresh, Complete(2)));
    assert_eq!(l.bar(0, 100).unwrap().pixels, 80);
    l.invalidate(0).unwrap();
    assert_eq!(l.bar(1, 100), None);
    assert_eq!(l.size(1), Some(Complete(2)));
    assert!(!Level::try_new(2, 2, 1024).unwrap().accept(t, Complete(4)));
}
#[test]
fn overflow_and_zero() {
    let l = level(&[Complete(u128::MAX), Complete(1)]);
    assert!(l.overflowed());
    assert_eq!(l.bar(0, 10), None);
    assert_eq!(
        level(&[Complete(0), Complete(0)])
            .bar(0, 112)
            .unwrap()
            .pixels,
        0
    );
    assert_eq!(
        level(&[Complete(1), Complete(999)])
            .bar(0, 112)
            .unwrap()
            .pixels,
        0
    );
}

#[test]
fn bounds_and_budget() {
    assert!(Level::try_new(1, usize::MAX, usize::MAX).is_none());
    assert!(Level::try_new(1, 100_000, 1024).is_none());
    let mut l = Level::try_new(1, 0, 0).unwrap();
    assert!(l.ticket(0).is_none());
    assert!(l.invalidate(0).is_none());
    assert!(l.bar(0, 112).is_none());
}

#[test]
fn replacing_a_contribution_does_not_double_count() {
    let mut l = level(&[Complete(10), Complete(10), Complete(20)]);
    for result in [Snapshot(8), Denied, Partial(7), Complete(80)] {
        let ticket = l.invalidate(2).unwrap();
        assert_eq!(l.bar(0, 100), None);
        assert!(l.accept(ticket, result));
    }
    assert_eq!(
        l.bar(0, 100),
        Some(Bar {
            pixels: 10,
            approximate: false
        })
    );
}
