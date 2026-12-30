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
        assert!((ms(250)..=ms(410)).contains(&interval));
        // Worst case 25ms before sending and another 25ms to see the reply.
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
