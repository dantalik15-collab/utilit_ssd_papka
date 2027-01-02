use folder_meter::{
    Size,
    records::component,
    scan::{self, Cache, Reading, Step::*},
};
use std::{cell::Cell, time::Duration};
#[test]
fn no_path_traversal_or_streams() {
    for s in ["", ".", "..", "a/b", "a\\b", "a:b", "a\0b"] {
        assert!(!component(&s.encode_utf16().collect::<Vec<_>>()));
    }
    assert!(component(&[0xd800, 0x444])); // preserve raw UTF-16 for native calls
    assert!(!component(&[97; 256]));
}
#[test]
fn large_first_branch_does_not_hold_up_siblings() {
    let mut left = [4000, 1, 0];
    let mut order = Vec::new();
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |i| {
            if left[i] == 0 {
                return Ok(End);
            }
            left[i] -= 1;
            Ok(Bytes(4096))
        },
        |i, _| order.push(i),
    )
    .unwrap();
    assert_eq!(order, [1, 2, 0]);
    assert_eq!(rows[0].size, Size::Complete(4000 * 4096));
    assert_eq!(rows[2].size, Size::Complete(0));
}
#[test]
fn skip_is_partial_limit_is_not_zero() {
    let mut steps = [Enter, Bytes(0), Skip, Bytes(50), End].into_iter();
    let rows = scan::run::<2, ()>(
        || Ok(()),
        |i| Ok(if i == 1 { Limit } else { steps.next().unwrap() }),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(
        rows[0],
        Reading {
            size: Size::Partial(50),
            visited: 4,
            skipped: 1,
            ..Reading::default()
        }
    );
    assert_eq!(rows[1].size, Size::Limited);
}
#[test]
fn cancelled_before_publication() {
    let ok = Cell::new(true);
    let error = scan::run::<1, _>(
        || ok.get().then_some(()).ok_or("cancelled"),
        |_| {
            ok.set(false);
            Ok(End)
        },
        |_, _| panic!(),
    );
    assert_eq!(error, Err("cancelled"));
}
#[test]
fn enumeration_error_cannot_complete() {
    let mut n = 0;
    let result = scan::run::<1, _>(
        || Ok(()),
        |_| {
            n += 1;
            if n == 1 { Ok(Bytes(32)) } else { Err("I/O") }
        },
        |_, _| panic!(),
    );
    assert_eq!(result, Err("I/O"));
}
#[test]
fn exact_limit_and_one_more() {
    for count in [scan::MAX_ENTRIES, scan::MAX_ENTRIES + 1] {
        let mut left = count;
        let rows = scan::run::<1, ()>(
            || Ok(()),
            |_| {
                if left == 0 {
                    return Ok(End);
                }
                left -= 1;
                Ok(Bytes(u64::MAX))
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            rows[0].size,
            if count > scan::MAX_ENTRIES {
                Size::Limited
            } else {
                Size::Complete(u128::from(count) * u128::from(u64::MAX))
            }
        );
    }
}
#[test]
fn cache_is_bounded_by_original_start_and_revocation_is_final() {
    let mut c = Cache::default();
    let valid = [Reading {
        size: Size::Complete(123),
        ..Reading::default()
    }];
    c.save(Duration::ZERO, valid);
    assert_eq!(c.get(Duration::from_secs(59), true), Some(valid));
    assert!(c.get(Duration::from_secs(60), true).is_none());
    c.save(Duration::ZERO, valid);
    assert!(c.get(Duration::ZERO, false).is_none());
    assert!(c.get(Duration::ZERO, true).is_none());
    c.save(
        Duration::ZERO,
        [Reading {
            size: Size::Partial(123),
            ..Reading::default()
        }],
    );
    assert!(c.get(Duration::ZERO, true).is_none());
}

#[test]
fn inaccessible_children_are_neither_empty_nor_cacheable() {
    let mut steps = [Skip, ChildDenied, HardLink(4096), End].into_iter();
    let result = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            Ok(match slot {
                0 => steps.next().unwrap(),
                1 => RootDenied,
                _ => End,
            })
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(
        result.map(|r| r.size),
        [Size::Partial(4096), Size::Denied, Size::Complete(0)]
    );
    assert_eq!(
        (result[0].skipped, result[0].denied, result[0].hard_links),
        (2, 1, 1)
    );
    let mut cache = Cache::default();
    cache.save(Duration::ZERO, result);
    assert!(cache.get(Duration::ZERO, true).is_none());
}

#[test]
fn short_start_helps_small_siblings_without_stranding_medium_ones() {
    fn measure(plan: scan::Schedule, second: u32) -> (Vec<(usize, u32)>, [Reading; 3]) {
        let mut left = [4000, second, 0];
        let work = Cell::new(0);
        let mut order = Vec::new();
        let rows = scan::run_with::<3, ()>(
            plan,
            || Ok(()),
            |i| {
                if left[i] == 0 {
                    return Ok(End);
                }
                left[i] -= 1;
                work.set(work.get() + 1);
                Ok(Bytes(4096))
            },
            |i, _| order.push((i, work.get())),
        )
        .unwrap();
        (order, rows)
    }
    let (old, expected) = measure(scan::Schedule::Baseline, 16);
    let (new, actual) = measure(scan::Schedule::ShortStart, 16);
    assert_eq!(old, [(1, 144), (2, 144), (0, 4016)]);
    assert_eq!(new, [(1, 48), (2, 144), (0, 4016)]);
    assert_eq!(expected, actual);
    let (new, _) = measure(scan::Schedule::ShortStart, 60);
    assert_eq!(new, [(1, 92), (2, 188), (0, 4060)]);
}

#[test]
fn suspended_scans_require_explicit_end_at_every_turn_boundary() {
    for n in [
        0u32, 1, 16, 17, 18, 31, 32, 33, 96, 127, 128, 129, 1151, 1152, 1153, 10_000,
    ] {
        let mut visits = [0; 3];
        let ends = Cell::new([false; 3]);
        let mut calls = 0;
        let sizes = [n, n.saturating_sub(1), (n + 1).min(scan::MAX_ENTRIES)];
        let rows = scan::run::<3, ()>(
            || Ok(()),
            |i| {
                assert!(!ends.get()[i]);
                if visits[i] == sizes[i] {
                    let mut done = ends.get();
                    done[i] = true;
                    ends.set(done);
                    return Ok(End);
                }
                visits[i] += 1;
                Ok(Bytes(u64::from(visits[i])))
            },
            |i, _| {
                assert!(ends.get()[i]);
                calls += 1;
            },
        )
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(visits, sizes);
        for (row, size) in rows.into_iter().zip(sizes) {
            assert_eq!(row.visited, size);
            let n = u128::from(size);
            assert_eq!(row.size, Size::Complete(n * (n + 1) / 2));
        }
    }
}

#[test]
fn cancellation_between_siblings_prevents_resuming_a_partial_branch() {
    let cancelled = Cell::new(false);
    let mut processed = 0;
    let result = scan::run::<3, _>(
        || if cancelled.get() { Err("stop") } else { Ok(()) },
        |i| match i {
            0 => {
                processed += 1;
                Ok(Bytes(1))
            }
            1 => Ok(End),
            _ => panic!("continued after cancellation"),
        },
        |i, _| {
            assert_eq!(i, 1);
            cancelled.set(true)
        },
    );
    assert_eq!(result, Err("stop"));
    assert_eq!(processed, 32);
}

#[test]
fn equal_folders_do_not_all_wait_at_the_short_turn_boundary() {
    for n in [16u32, 17, 18, 31, 32, 33, 127] {
        let mut left = [n; 20];
        let count = Cell::new(0);
        let mut order = Vec::new();
        scan::run::<20, ()>(
            || Ok(()),
            |i| {
                if left[i] == 0 {
                    return Ok(End);
                }
                count.set(count.get() + 1);
                left[i] -= 1;
                Ok(Bytes(1))
            },
            |_, _| order.push(count.get()),
        )
        .unwrap();
        assert_eq!(order[0], if n < 32 { n } else { 64 + n });
        assert_eq!(order[18], 19 * n);
        assert_eq!(order[19], 20 * n);
    }
}

#[test]
fn no_work_for_an_empty_level() {
    assert_eq!(
        scan::run::<0, ()>(|| Ok(()), |_| panic!(), |_, _| panic!()),
        Ok([])
    );
}

#[test]
fn paired_schedules_agree_across_mixed_levels() {
    fn scan_sizes(plan: scan::Schedule, sizes: [u32; 3]) -> [Reading; 3] {
        let mut left = sizes;
        let mut ready = [false; 3];
        let result = scan::run_with::<3, ()>(
            plan,
            || Ok(()),
            |i| {
                if left[i] == 0 {
                    return Ok(End);
                }
                left[i] -= 1;
                Ok(Bytes(1))
            },
            |i, row| {
                assert!(!ready[i]);
                ready[i] = true;
                assert_eq!(row.size, Size::Complete(sizes[i].into()));
            },
        )
        .unwrap();
        assert_eq!(ready, [true; 3]);
        result
    }
    for i in [
        0, 1, 16, 17, 18, 31, 32, 33, 96, 127, 128, 129, 1151, 1152, 1153, 10_000,
    ] {
        for j in 0..=512 {
            let sizes = [i, j, 512 - j];
            assert_eq!(
                scan_sizes(scan::Schedule::Baseline, sizes),
                scan_sizes(scan::Schedule::default(), sizes)
            );
        }
    }
}

#[test]
fn large_tree_finishes_but_an_over_limit_neighbour_cannot_be_cached() {
    let mut left = [101_000, scan::MAX_ENTRIES + 1, 0];
    let mut order = Vec::new();
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            if left[slot] == 0 {
                return Ok(End);
            }
            left[slot] -= 1;
            if slot == 0 && left[slot] % 101 == 0 {
                Ok(Enter)
            } else {
                Ok(Bytes(4096))
            }
        },
        |slot, _| order.push(slot),
    )
    .unwrap();
    assert_eq!(order, [2, 0, 1]);
    assert_eq!(rows.map(|r| r.visited), [101_000, scan::MAX_ENTRIES, 0]);
    assert_eq!(
        rows.map(|r| r.size),
        [
            Size::Complete(100_000 * 4096),
            Size::Limited,
            Size::Complete(0)
        ]
    );
    let mut cache = Cache::default();
    cache.save(Duration::ZERO, rows);
    assert!(cache.get(Duration::ZERO, true).is_none());
}

#[test]
fn small_folder_in_any_of_three_slots_finishes_before_large_neighbours() {
    for slot in 0..3 {
        for files in [0, 1, 16, 31] {
            let mut left = [100_000; 3];
            left[slot] = files;
            let work = Cell::new(0);
            let mut done = Vec::new();
            let rows = scan::run::<3, ()>(
                || Ok(()),
                |i| {
                    if left[i] == 0 {
                        return Ok(End);
                    }
                    left[i] -= 1;
                    work.set(work.get() + 1);
                    Ok(Bytes(4096))
                },
                |i, _| done.push((i, work.get())),
            )
            .unwrap();
            assert_eq!(done[0], (slot, 32 * slot + files));
            assert_eq!(rows[slot].size, Size::Complete((files as u128) * 4096));
            assert_eq!(work.get(), 200_000 + files);
            assert_eq!(left, [0; 3]);
        }
    }
}

#[test]
fn invalidation_with_two_paused_folders_cannot_publish_or_resume_them() {
    let stop = Cell::new(false);
    let mut visits = [0; 3];
    let mut order = Vec::new();
    let result = scan::run::<3, _>(
        || if stop.get() { Err("changed") } else { Ok(()) },
        |i| {
            assert!(!stop.get());
            if i == 2 && visits[i] == 16 {
                return Ok(End);
            }
            visits[i] += 1;
            Ok(Bytes(1))
        },
        |slot, _| {
            order.push(slot);
            stop.set(true);
        },
    );
    assert_eq!(result, Err("changed"));
    assert_eq!(order, [2]);
    assert_eq!(visits, [32, 32, 16]);
}

#[test]
fn two_branches_still_give_a_small_sibling_an_early_turn() {
    let mut remaining = [256, 1];
    let mut order = Vec::new();
    let result = scan::run::<2, ()>(
        || Ok(()),
        |i| {
            if remaining[i] == 0 {
                return Ok(End);
            }
            remaining[i] -= 1;
            Ok(Bytes(1))
        },
        |i, _| order.push(i),
    )
    .unwrap();
    assert_eq!(order, [1, 0]);
    assert_eq!(result.map(|row| row.visited), [256, 1]);
}

#[test]
fn first_result_delay_is_bounded_across_turn_boundaries() {
    fn first(plan: scan::Schedule, mut left: [u32; 3]) -> u32 {
        let work = Cell::new(0);
        let mut first = None;
        let rows = scan::run_with::<3, ()>(
            plan,
            || Ok(()),
            |i| {
                if left[i] == 0 {
                    return Ok(End);
                }
                left[i] -= 1;
                work.set(work.get() + 1);
                Ok(Bytes(4096))
            },
            |_, _| {
                first.get_or_insert(work.get());
            },
        )
        .unwrap();
        assert_eq!(rows.iter().map(|r| r.visited).sum::<u32>(), work.get());
        assert_eq!(left, [0; 3]);
        first.unwrap()
    }
    let sizes = [
        0, 1, 16, 17, 18, 31, 32, 33, 96, 127, 128, 129, 1151, 1152, 1153, 4096,
    ];
    let mut outcomes = [0; 3];
    for a in sizes {
        for b in sizes {
            for c in sizes {
                let jobs = [a, b, c];
                let old = first(scan::Schedule::ShortStart, jobs);
                let new = first(scan::Schedule::default(), jobs);
                assert!(new <= old + 32, "{jobs:?} delayed from {old} to {new}");
                assert!(old <= new + 192, "{jobs:?} unexpected early delivery");
                outcomes[match new.cmp(&old) {
                    std::cmp::Ordering::Less => 0,
                    std::cmp::Ordering::Equal => 1,
                    std::cmp::Ordering::Greater => 2,
                }] += 1;
            }
        }
    }
    println!(
        "LAB_ORDER earlier={} same={} later={}",
        outcomes[0], outcomes[1], outcomes[2]
    );
    assert!(outcomes[0] > 0 && outcomes[2] > 0);
}

#[test]
fn refresh_uses_only_previous_work_and_preserves_original_slots() {
    use folder_meter::snapshot::Builder;
    let mut builder = Builder::lab();
    let mut counts = [32, 31, 0];
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            if counts[slot] == 0 {
                return Ok(End);
            }
            counts[slot] -= 1;
            // Many empty files in slot 0, much more space in slot 1.
            let bytes = if slot == 1 { 1 << 30 } else { 0 };
            builder.add_file(slot + 1, bytes).unwrap();
            Ok(Bytes(bytes))
        },
        |_, _| {},
    )
    .unwrap();
    let plan = builder.finish(rows).unwrap().refresh_schedule();
    assert!(matches!(plan, scan::Schedule::Refresh([false, true, true])));
    let mut left = [1, 2, 3];
    let mut seen = Vec::new();
    let fresh = scan::run_with::<3, ()>(
        plan,
        || Ok(()),
        |slot| {
            if left[slot] == 0 {
                return Ok(End);
            }
            left[slot] -= 1;
            Ok(Bytes(4096))
        },
        |slot, _| seen.push(slot),
    )
    .unwrap();
    assert_eq!(seen, [1, 2, 0]);
    assert_eq!(
        fresh.map(|r| r.size),
        [4096, 8192, 12288].map(Size::Complete)
    );
}

#[test]
fn stale_refresh_hints_cannot_skip_work_or_change_errors() {
    for mask in 0..8 {
        let short = std::array::from_fn(|i| mask & (1 << i) != 0);
        let mut calls = Vec::new();
        let mut visited = [0; 3];
        let rows = scan::run_with::<3, ()>(
            scan::Schedule::Refresh(short),
            || Ok(()),
            |i| {
                calls.push(i);
                visited[i] += 1;
                Ok(match (i, visited[i]) {
                    (0, 129) => Limit,
                    (1, 130) => End,
                    (2, 1154) => End,
                    (1, 33) => ChildDenied,
                    _ => Bytes(1),
                })
            },
            |_, _| {},
        )
        .unwrap();
        let mut order = [0, 1, 2];
        order.sort_by_key(|&slot| !short[slot]);
        for (turn, slot) in order.into_iter().enumerate() {
            assert_eq!(calls[turn * 32..turn * 32 + 32], [slot; 32]);
        }
        assert_eq!(
            rows.map(|r| r.size),
            [Size::Limited, Size::Partial(128), Size::Complete(1153)]
        );
        assert_eq!(rows[1].denied, 1);
        assert_eq!(visited, [129, 130, 1154]);
    }
}

#[test]
fn an_unconsumed_page_gives_way_once_and_keeps_its_full_second_turn() {
    let mut calls = [0; 3];
    let mut done = Vec::new();
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            calls[slot] += 1;
            Ok(match (slot, calls[slot]) {
                (0 | 1, 1) => Defer,
                (0 | 1, 129) | (2, 1) => End,
                _ => Bytes(1),
            })
        },
        |slot, _| done.push(slot),
    )
    .unwrap();
    assert_eq!(done, [2, 1, 0]);
    assert_eq!(rows.map(|r| r.visited), [127, 127, 0]);
    assert_eq!(rows.map(|r| r.size), [127, 127, 0].map(Size::Complete));
}

#[test]
fn invalid_repeated_deferrals_stop_and_cannot_publish_zero() {
    let mut calls = [0; 3];
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            calls[slot] += 1;
            assert!(calls[slot] <= 2);
            Ok(if slot == 1 && calls[slot] == 1 {
                Bytes(42)
            } else {
                Defer
            })
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(rows.map(|row| row.size), [Size::Limited; 3]);
    assert_eq!(calls, [2; 3]);
}

#[test]
fn discovery_needs_two_delays_and_never_uses_a_size_guess() {
    use scan::Schedule;
    let ms = Duration::from_millis;
    let quick = (ms(0), ms(0));
    let slow = (ms(10), ms(10));
    for first in [(ms(9), ms(100)), (ms(100), ms(9)), quick] {
        assert!(matches!(
            Schedule::after_discovery([first, quick, quick]),
            Schedule::ThreeWay
        ));
    }
    for mask in 0..8 {
        let costs = std::array::from_fn(|i| if mask & (1 << i) != 0 { slow } else { quick });
        let mut order = Vec::new();
        let mut seen = [false; 3];
        let rows = scan::run_with::<3, ()>(
            Schedule::after_discovery(costs),
            || Ok(()),
            |i| {
                if std::mem::replace(&mut seen[i], true) {
                    return Ok(End);
                }
                Ok(if i == 1 {
                    ChildDenied
                } else {
                    Bytes(100 + i as u64)
                })
            },
            |i, _| order.push(i),
        )
        .unwrap();
        let mut expected = [0, 1, 2];
        expected.sort_by_key(|i| mask & (1 << i) != 0);
        assert_eq!(order, expected);
        assert_eq!(
            rows.map(|r| r.size),
            [Size::Complete(100), Size::Partial(0), Size::Complete(102)]
        );
    }
}

#[test]
fn linked_names_each_contribute_but_cannot_replace_the_watched_cache() {
    let mut steps = [
        HardLink(0),
        HardLink(u64::MAX),
        HardLink(u64::MAX),
        Bytes(1),
        End,
    ]
    .into_iter();
    let rows = scan::run::<3, ()>(
        || Ok(()),
        |slot| {
            Ok(if slot == 1 {
                steps.next().unwrap()
            } else {
                End
            })
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(
        rows[1],
        Reading {
            size: Size::Complete(2 * u128::from(u64::MAX) + 1),
            visited: 4,
            skipped: 0,
            denied: 0,
            hard_links: 3
        }
    );
    let mut cache = Cache::default();
    cache.save(Duration::ZERO, [rows[0]; 3]);
    assert!(cache.get(Duration::ZERO, true).is_some());
    cache.save(Duration::ZERO, rows);
    assert_eq!(cache.get(Duration::ZERO, true), None);
}
