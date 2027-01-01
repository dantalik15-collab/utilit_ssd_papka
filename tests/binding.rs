use folder_meter::binding::*;
use std::time::Duration;
fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
    Bounds {
        left,
        top,
        right,
        bottom,
    }
}
fn fixture() -> (Shell, Layout) {
    let s = Shell {
        level: folder_meter::lab::LabLevel::ROOT,
        view: 3,
        bounds: rect(-200, -20, 0, 100),
        columns: 2,
        size_column: 1,
        origins: [(-190, 4), (-190, 24), (-190, 44)],
    };
    let mut l = Layout {
        headers: vec![
            Header {
                id: RuntimeId::new(&[1, 0]).unwrap(),
                rect: rect(-100, -20, 0, 0),
                size_label: true,
            },
            Header {
                id: RuntimeId::new(&[1, 1]).unwrap(),
                rect: rect(-200, -20, -100, 0),
                size_label: false,
            },
        ],
        rows: vec![],
    };
    for (i, (name, y)) in NAMES.into_iter().zip([0, 20, 40]).enumerate() {
        l.rows.push(Row {
            id: RuntimeId::new(&[2, i as i32]).unwrap(),
            name: name.into(),
            rect: rect(-200, y, 0, y + 20),
            sizes: vec![SizeCell {
                id: RuntimeId::new(&[3, i as i32]).unwrap(),
                rect: rect(-99, y, -2, y + 20),
                empty: true,
            }],
        });
    }
    (s, l)
}
#[test]
fn different_api_order_and_negative_monitor_coordinates() {
    let (s, mut l) = fixture();
    l.rows.reverse();
    let cells = bind(&s, &l).unwrap();
    assert_eq!(cells.map(|r| r.top), [0, 20, 40]);
    assert_eq!(l.row_spans(), Ok([(0, 20), (20, 40), (40, 60)]));
    l.rows[0].name = NAMES[0].into();
    assert!(l.row_spans().is_err());
    l.rows.pop();
    assert!(l.row_spans().is_err());
}
#[test]
fn wrong_object_at_same_name_or_position() {
    let (mut s, mut l) = fixture();
    s.origins.swap(0, 1);
    assert!(bind(&s, &l).is_err());
    s.origins.swap(0, 1);
    l.rows[1].name = NAMES[0].into();
    assert!(bind(&s, &l).is_err());
    l.rows.pop();
    assert!(bind(&s, &l).is_err());
}
#[test]
fn column_moved_or_duplicated() {
    let (mut s, mut l) = fixture();
    s.size_column = 0;
    assert!(bind(&s, &l).is_err());
    s.size_column = 1;
    l.headers[1].size_label = true;
    assert!(bind(&s, &l).is_err());
    l.headers[1].size_label = false;
    l.headers[0].rect.left -= 1;
    assert!(bind(&s, &l).is_err());
}
#[test]
fn no_blank_cell_proof_no_result() {
    let (s, mut l) = fixture();
    let c = l.rows[0].sizes[0].clone();
    for sizes in [
        vec![],
        vec![c.clone(), c.clone()],
        vec![SizeCell { empty: false, ..c }],
        vec![SizeCell {
            rect: rect(-120, 0, -1, 20),
            ..c
        }],
        vec![SizeCell {
            rect: rect(-80, 10, -10, 21),
            ..c
        }],
    ] {
        l.rows[0].sizes = sizes;
        assert!(bind(&s, &l).is_err());
    }
}
#[test]
fn clipped_or_overlapping() {
    let (s, mut l) = fixture();
    l.rows[1].rect.top = 19;
    assert!(bind(&s, &l).is_err());
    l.rows[1].rect.top = 20;
    l.rows[0].rect.left = -201;
    assert!(bind(&s, &l).is_err());
}
#[test]
fn navigation_reflow_and_deadline() {
    let (s, l) = fixture();
    assert!(confirm(&s, &s, &l, &l, MAX_AGE - Duration::from_millis(1)).is_ok());
    assert!(confirm(&s, &s, &l, &l, MAX_AGE).is_err());
    let mut changed = s.clone();
    changed.view += 1;
    assert!(confirm(&s, &changed, &l, &l, Duration::ZERO).is_err());
    let mut other = l.clone();
    other.rows[0].sizes[0].rect.left += 1;
    assert!(confirm(&s, &s, &l, &other, Duration::ZERO).is_err());
}

#[test]
fn unchanged_cells_do_not_hide_layout_changes_or_revive_a_trial() {
    let (shell, layout) = fixture();
    let original = bind(&shell, &layout).unwrap();
    for change in 0..4 {
        let mut trial = Trial::default();
        for _ in 0..2 {
            assert_eq!(
                trial.accept(
                    shell.clone(),
                    &shell,
                    layout.clone(),
                    &layout,
                    Duration::ZERO
                ),
                Ok(original)
            );
        }
        let mut next = shell.clone();
        let mut ui = layout.clone();
        match change {
            0 => next.origins[0].0 += 1,
            1 => ui.headers[1].rect.left += 1,
            2 => ui.rows[1].rect.left += 1,
            _ => {
                next.origins.swap(0, 1);
                ui.rows[0].name = NAMES[1].into();
                ui.rows[1].name = NAMES[0].into();
            }
        }
        let new_cells = bind(&next, &ui).unwrap();
        assert_eq!(new_cells == original, change != 3);
        assert!(
            trial
                .accept(next.clone(), &next, ui.clone(), &ui, Duration::ZERO)
                .is_err()
        );
        assert_eq!(
            trial.accept(
                shell.clone(),
                &shell,
                layout.clone(),
                &layout,
                Duration::ZERO
            ),
            Err("view revoked")
        );
    }
}

#[test]
fn missed_deadline_or_occupied_cell_permanently_revokes_trial() {
    let (shell, layout) = fixture();
    for expired in [true, false] {
        let mut trial = Trial::default();
        trial
            .accept(
                shell.clone(),
                &shell,
                layout.clone(),
                &layout,
                Duration::ZERO,
            )
            .unwrap();
        let mut next = layout.clone();
        if !expired {
            next.rows[2].sizes[0].empty = false;
        }
        let elapsed = if expired { MAX_AGE } else { Duration::ZERO };
        assert!(
            trial
                .accept(shell.clone(), &shell, next.clone(), &next, elapsed)
                .is_err()
        );
        assert_eq!(
            trial.accept(
                shell.clone(),
                &shell,
                layout.clone(),
                &layout,
                Duration::ZERO
            ),
            Err("view revoked")
        );
    }
}

#[test]
fn runtime_ids_keep_all_words_and_length_without_logging_them() {
    assert!(RuntimeId::new(&[]).is_err());
    assert!(RuntimeId::new(&[1; MAX_RUNTIME_WORDS + 1]).is_err());
    let mut full = [i32::MIN; MAX_RUNTIME_WORDS];
    let a = RuntimeId::new(&full).unwrap();
    full[MAX_RUNTIME_WORDS - 1] = i32::MAX;
    assert_ne!(a, RuntimeId::new(&full).unwrap());
    assert_ne!(
        RuntimeId::new(&[-1]).unwrap(),
        RuntimeId::new(&[-1, 0]).unwrap()
    );
    assert_eq!(format!("{a:?}"), "RuntimeId(..)");
}

#[test]
fn repeated_runtime_ids_are_rejected_across_all_roles() {
    let (shell, layout) = fixture();
    let mut cases = 0;
    for first in 0..8 {
        for second in 0..first {
            let mut l = layout.clone();
            let mut ids: Vec<_> = l
                .headers
                .iter_mut()
                .map(|h| &mut h.id)
                .chain(
                    l.rows
                        .iter_mut()
                        .flat_map(|r| [&mut r.id, &mut r.sizes[0].id]),
                )
                .collect();
            *ids[first] = *ids[second];
            assert_eq!(bind(&shell, &l), Err("ambiguous RuntimeId"));
            cases += 1;
        }
    }
    assert_eq!(cases, 28);
}

#[test]
fn replacement_at_identical_coordinates_revokes_every_role() {
    let (shell, layout) = fixture();
    let cells = bind(&shell, &layout).unwrap();
    for i in 0..8 {
        let mut next = layout.clone();
        let other = RuntimeId::new(&[77, -5, i as i32]).unwrap();
        match i {
            0..=1 => next.headers[i].id = other,
            2..=4 => next.rows[i - 2].id = other,
            _ => next.rows[i - 5].sizes[0].id = other,
        }
        // Both views are individually valid and yield exactly the same rectangles.
        assert_eq!(bind(&shell, &next), Ok(cells));
        assert_eq!(
            confirm(&shell, &shell, &layout, &next, Duration::ZERO),
            Err("unstable view")
        );
        let mut trial = Trial::default();
        let mut accept =
            |l: &Layout| trial.accept(shell.clone(), &shell, l.clone(), l, Duration::ZERO);
        assert_eq!(accept(&layout), Ok(cells));
        assert_eq!(accept(&next), Err("layout changed between confirmations"));
        assert_eq!(accept(&layout), Err("view revoked"));
    }
}

#[test]
fn full_header_budget_checks_the_last_cell() {
    let (mut shell, mut layout) = fixture();
    shell.columns = 32;
    shell.size_column = 31;
    shell.bounds.left = -500;
    for i in 0..30 {
        let left = -500 + i * 10;
        layout.headers.push(Header {
            id: RuntimeId::new(&[4, i]).unwrap(),
            rect: rect(left, -20, left + 10, 0),
            size_label: false,
        });
    }
    assert!(bind(&shell, &layout).is_ok());
    layout.rows[2].sizes[0].id = layout.headers[31].id;
    assert_eq!(bind(&shell, &layout), Err("ambiguous RuntimeId"));
}

#[test]
fn different_parents_cannot_share_a_trial_even_with_identical_rows() {
    use folder_meter::lab::{LAST_LEVEL, LabLevel};
    let (mut shell, layout) = fixture();
    for depth in 0..=LAST_LEVEL {
        shell.level = LabLevel::new(depth).unwrap();
        for other in 0..=LAST_LEVEL {
            if other == depth {
                continue;
            }
            let mut next = shell.clone();
            next.level = LabLevel::new(other).unwrap();
            assert!(confirm(&shell, &next, &layout, &layout, Duration::ZERO).is_err());
            let mut trial = Trial::default();
            let mut accept =
                |s: &Shell| trial.accept(s.clone(), s, layout.clone(), &layout, Duration::ZERO);
            assert!(accept(&shell).is_ok());
            assert!(accept(&next).is_err());
            assert_eq!(accept(&shell), Err("view revoked"));
        }
    }
}
