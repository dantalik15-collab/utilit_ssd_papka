use folder_meter::{
    binding::Bounds,
    overlay::{Frame, renew},
};
use std::time::Duration;

fn frame() -> Frame {
    let area = Bounds {
        left: -1900,
        top: -600,
        right: 0,
        bottom: 400,
    };
    Frame {
        level: folder_meter::lab::LabLevel::ROOT,
        window: 1,
        pid: 2,
        born: 3,
        rect: area,
        view: 4,
        viewport: area,
        row_spans: [(-452, -423), (-512, -483), (-482, -453)],
        dpi: 96,
        cells: [-450, -510, -480].map(|top| Bounds {
            left: -300,
            top,
            right: -100,
            bottom: top + 25,
        }),
    }
}

#[test]
fn negative_monitor_and_sorted_rows() {
    let p = frame().plan(70, 17).unwrap();
    assert_eq!(
        (p.strip.top, p.width, p.height, p.track, p.thickness),
        (-510, 200, 85, 112, 6)
    );
}
#[test]
fn dpi_and_exact_fit() {
    let mut f = frame();
    f.dpi = 144;
    assert_eq!(f.plan(104, 24).unwrap().track, 72);
    assert_eq!(f.plan(105, 24).unwrap().track, 0);
    assert_eq!(f.plan(188, 24).unwrap().track, 0);
    assert!(f.plan(189, 24).is_err());
    assert!(f.plan(20, 26).is_err());
    f.dpi = 0;
    assert!(f.plan(20, 10).is_err());
}
#[test]
fn reject_clipping_overlap_and_excess_allocation() {
    let mut f = frame();
    f.cells[0].top = -470;
    assert!(f.plan(20, 12).is_err());
    f = frame();
    f.viewport.right = -101;
    assert!(f.plan(20, 12).is_err());
    f = frame();
    f.cells[0].left -= 1;
    assert!(f.plan(20, 12).is_err());
    for x in [-1800, i32::MIN] {
        f = frame();
        f.rect.left = x;
        f.viewport.left = x;
        f.cells[0].bottom = 0;
        for c in &mut f.cells {
            c.left = x;
        }
        assert!(f.plan(20, 12).is_err());
    }
}
#[test]
fn late_answers_never_revive_a_stale_frame() {
    let f = frame();
    let check = |start, now| {
        renew(
            &f,
            &f,
            Duration::from_millis(10),
            Duration::from_millis(start),
            Duration::from_millis(now),
        )
    };
    assert!(check(350, 509).is_ok());
    assert!(check(350, 510).is_err());
    assert!(check(350, 349).is_err());
    assert!(check(10, 350).is_err());
    assert!(check(9, 350).is_err());
}
#[test]
fn reject_new_process_tab_dpi_or_row_order() {
    let f = frame();
    let mut moved = f;
    moved.cells.swap(0, 1);
    for next in [
        Frame { born: 42, ..f },
        Frame { pid: 42, ..f },
        Frame { view: 42, ..f },
        Frame { dpi: 120, ..f },
        moved,
    ] {
        assert!(
            renew(
                &f,
                &next,
                Duration::ZERO,
                Duration::from_millis(80),
                Duration::from_millis(100)
            )
            .is_err()
        );
    }
}

#[test]
fn refresh_adapts_to_delay_without_extending_expiry() {
    use folder_meter::overlay::refresh_after;
    let ms = Duration::from_millis;
    let f = frame();
    for delay in [0, 25, 100, 160, 490, 510, 600] {
        let interval = refresh_after(ms(delay));
        assert!((ms(250)..=ms(350)).contains(&interval));
        // The binding check alone still enforces the 500 ms hard limit.
        // A visible popup additionally checks next_wait before accepting a reply.
        let sent = interval + ms(25);
        let received = sent + ms(delay + 25);
        assert_eq!(
            renew(&f, &f, Duration::ZERO, sent, received).is_ok(),
            delay <= 160
        );
    }
    assert!(refresh_after(ms(25)) > ms(330));
    assert!(refresh_after(ms(160)) < ms(330));
    assert_eq!(refresh_after(Duration::MAX), ms(250));
}

#[test]
fn late_reply_cannot_transfer_bars_to_a_parent_or_child() {
    use folder_meter::lab::{LAST_LEVEL, LabLevel};
    let mut before = frame();
    for i in 0..=LAST_LEVEL {
        before.level = LabLevel::new(i).unwrap();
        for j in 0..=LAST_LEVEL {
            let after = Frame {
                level: LabLevel::new(j).unwrap(),
                ..before
            };
            let result = renew(
                &before,
                &after,
                Duration::ZERO,
                Duration::from_millis(210),
                Duration::from_millis(220),
            );
            assert_eq!(result.is_ok(), i == j);
        }
    }
}

#[test]
fn no_confirmation_preserves_time_to_destroy_the_layer() {
    use folder_meter::overlay::next_wait;
    let ms = Duration::from_millis;
    for start in [0, 330, 1_000, 5_300] {
        let start = ms(start);
        let mut now = start;
        let mut wakes = 0;
        while let Ok(wait) = next_wait(now, start, None) {
            assert!((1..=25).contains(&wait));
            wakes += 1;
            now += ms(u64::from(wait));
        }
        assert_eq!(wakes, 18);
        assert_eq!(now - start, ms(440));
        for delayed in [440, 441, 480, 490, 500, 510, 600] {
            assert!(next_wait(start + ms(delayed), start, None).is_err());
        }
    }
}

#[test]
fn wait_is_bounded_by_trial_expiry_and_next_capture() {
    use folder_meter::overlay::next_wait;
    let ms = Duration::from_millis;
    assert_eq!(
        next_wait(ms(300), ms(310), None),
        Err("invalid capture time")
    );
    assert_eq!(next_wait(ms(340), ms(0), Some(ms(350))), Ok(10));
    assert_eq!(next_wait(ms(400), ms(0), None), Ok(25));
    assert_eq!(next_wait(ms(350), ms(0), Some(ms(350))), Ok(1));
    assert_eq!(next_wait(ms(439), ms(0), None), Ok(1));
    assert!(next_wait(Duration::from_micros(439_001), ms(0), None).is_err());
    assert_eq!(next_wait(ms(5994), ms(5700), None), Ok(6));
    assert_eq!(next_wait(ms(6000), ms(5700), None), Ok(0));
    assert_eq!(next_wait(Duration::MAX, Duration::MAX, None), Ok(0));
}

#[test]
fn scheduling_allows_normal_confirmation_but_not_a_stalled_provider() {
    use folder_meter::overlay::{next_wait, refresh_after};
    let ms = Duration::from_millis;
    let f = frame();
    for delay in [0, 25, 100, 160, 490, 510, 600] {
        let interval = refresh_after(ms(delay));
        let mut now = Duration::ZERO;
        while now < interval {
            let wait = next_wait(now, Duration::ZERO, Some(interval)).unwrap();
            assert!(wait > 0);
            now += ms(u64::from(wait));
        }
        assert_eq!(now, interval);
        let delivered = now + ms(delay + 25);
        let valid = next_wait(delivered, Duration::ZERO, None).is_ok()
            && renew(&f, &f, Duration::ZERO, now, delivered).is_ok();
        assert_eq!(valid, delay <= 160);
    }
}

#[test]
fn confirmation_late_for_display_cannot_restart_the_visible_trial() {
    use folder_meter::binding::MAX_AGE;
    use folder_meter::overlay::{CLOSE_AFTER, next_wait, refresh_after};
    let ms = Duration::from_millis;
    assert_eq!(MAX_AGE - CLOSE_AFTER, ms(60));
    let f = frame();
    // Try several renewals with different absolute start times. A matching
    // response can pass the hard binding check but be too late for display.
    for last in [ms(0), ms(350), ms(1750), ms(5100)] {
        let start = last + refresh_after(ms(10));
        assert_eq!(start - last, ms(350));
        for age in 350..=520 {
            let at = last + ms(age);
            let accepted = next_wait(at, last, None).is_ok_and(|wait| wait > 0)
                && renew(&f, &f, last, start, at).is_ok();
            assert_eq!(accepted, age < 440);
        }
    }
}

#[test]
fn expiry_keeps_room_for_late_wakeups_without_spinning() {
    use folder_meter::{
        binding::MAX_AGE,
        overlay::{CLOSE_AFTER, next_wait},
    };
    let ms = Duration::from_millis;
    for jitter in 0..=50 {
        let mut now = ms(0);
        let mut polls = 0;
        while let Ok(wait) = next_wait(now, ms(0), None) {
            assert!((1..=25).contains(&wait));
            polls += 1;
            now += ms(u64::from(wait) + jitter);
        }
        assert!(polls <= 18);
        assert!(now >= CLOSE_AFTER && now <= CLOSE_AFTER + ms(jitter));
        assert!(now + ms(9) < MAX_AGE);
    }
}

#[test]
fn hover_covers_row_margins_without_expanding_the_bitmap() {
    let f = frame();
    let plan = f.plan(70, 17).unwrap();
    assert_eq!((plan.strip.top, plan.strip.bottom), (-510, -425));
    for x in [-1900, -1800, -300, -1] {
        for (top, bottom) in f.row_spans {
            assert!(f.pointer_over_rows(x, top));
            assert!(f.pointer_over_rows(x, bottom - 1));
            assert!(!f.pointer_over_rows(x, bottom));
        }
    }
    for x in [i32::MIN, -1901, 0, i32::MAX] {
        assert!(!f.pointer_over_rows(x, -511));
    }
}

#[test]
fn invalid_or_changed_row_margins_fail_even_with_identical_cells() {
    let f = frame();
    for span in [
        (-451, -451),
        (-449, -423),
        (-452, -426),
        (-454, -423),
        (-452, 401),
    ] {
        let mut changed = f;
        changed.row_spans[0] = span;
        assert!(changed.plan(70, 17).is_err());
    }
    let mut next = f;
    next.row_spans[0].0 += 1;
    assert!(next.plan(70, 17).is_ok());
    assert!(
        renew(
            &f,
            &next,
            Duration::ZERO,
            Duration::from_millis(50),
            Duration::from_millis(70)
        )
        .is_err()
    );
}

#[test]
fn layer_rejects_late_confirmation_even_when_latest_measurement_is_fresh() {
    use folder_meter::overlay::{CLOSE_AFTER, renew_layer};
    let f = frame();
    let ms = Duration::from_millis;
    for age in 0..=500 {
        let reply = renew_layer(&f, &f, ms(5), ms(6), ms(5 + age));
        assert_eq!(reply == Ok(true), age > 0 && ms(age) < CLOSE_AFTER);
    }
    assert_eq!(renew_layer(&f, &f, ms(5700), ms(5998), ms(6000)), Ok(false));
    assert!(renew_layer(&f, &f, ms(5), ms(4), ms(7)).is_err());
    assert!(renew_layer(&f, &f, ms(5), ms(9), ms(8)).is_err());
}

#[test]
fn identical_cells_do_not_transfer_the_layer_to_another_window() {
    use folder_meter::overlay::renew_layer;
    let f = frame();
    let ms = Duration::from_millis;
    for next in [
        Frame { window: 10, ..f },
        Frame { pid: 10, ..f },
        Frame { born: 10, ..f },
        Frame { view: 10, ..f },
        Frame { dpi: 120, ..f },
        Frame {
            level: folder_meter::lab::LabLevel::new(1).unwrap(),
            ..f
        },
        Frame {
            rect: Bounds {
                right: 100,
                ..f.rect
            },
            ..f
        },
        Frame {
            viewport: Bounds {
                right: -1,
                ..f.viewport
            },
            ..f
        },
    ] {
        assert_eq!(next.cells, f.cells);
        assert!(renew_layer(&f, &next, ms(0), ms(30), ms(40)).is_err());
    }
}
