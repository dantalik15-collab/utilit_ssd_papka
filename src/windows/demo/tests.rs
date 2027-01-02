use super::*;
use folder_meter::{scan::Reading, snapshot::Builder};
fn complete(sizes: [u128; 3]) -> [Reading; 3] {
    sizes.map(|size| Reading {
        size: Size::Complete(size),
        ..Reading::default()
    })
}
#[test]
fn report_navigates_multiple_pages_and_restores_selection() {
    let mut builder = Builder::lab();
    for n in 1..=5 {
        let id = builder.enter(1, &[48 + n]).unwrap();
        builder.add_file(id, n.into()).unwrap();
    }
    let r = Report::new(builder.finish(complete([15, 0, 0])).unwrap()).unwrap();
    let mut v = View {
        report: true,
        ..View::default()
    };
    r.input(&mut v, 13);
    assert_eq!(v.folder, Some(1));
    r.input(&mut v, 34);
    assert_eq!(v.row, 3);
    assert_eq!(r.snapshot.child_bar(1, 3, 150).unwrap().pixels, 40);
    r.input(&mut v, 40);
    r.input(&mut v, 13);
    assert_eq!(r.current(v).direct(), 5);
    assert!(r.current(v).children().is_empty());
    r.input(&mut v, 13);
    r.input(&mut v, 8);
    assert_eq!((v.folder, v.row), (Some(1), 4));
    r.input(&mut v, 27);
    assert_eq!((v.folder, v.row), (None, 0));
}
#[test]
fn report_sort_preserves_identity_on_ties_back_and_page_change() {
    let mut b = Builder::lab();
    for (i, n) in [2, 0, 9, 2, 7].into_iter().enumerate() {
        let id = b.enter(1, &[65 + i as u16]).unwrap();
        b.add_file(id, n).unwrap();
    }
    b.add_file(2, 30).unwrap();
    let r = Report::new(b.finish(complete([20, 30, 0])).unwrap()).unwrap();
    let mut v = View {
        report: true,
        ..View::default()
    };
    r.input(&mut v, 83);
    assert_eq!(v.row, 1);
    r.input(&mut v, 13);
    assert_eq!(v.folder, Some(1));
    assert_eq!(r.order(v), [2, 4, 0, 3, 1]);
    r.input(&mut v, 35);
    let empty = r.child(v, v.row).unwrap();
    assert_eq!(r.snapshot.folders()[empty].name(), "B");
    r.input(&mut v, 13);
    assert_eq!(r.current(v).total(), 0);
    r.input(&mut v, 8);
    assert_eq!(v.row, 4);
    r.input(&mut v, 83);
    assert_eq!(v.row, 1);
    assert_eq!(r.child(v, v.row), Some(empty));
    r.input(&mut v, 8);
    assert_eq!((v.folder, v.row), (None, 0));
}

#[test]
fn native_report_worker_wakes_window_and_refresh_clears_all_old_state() {
    use windows::Win32::System::Threading::WaitForSingleObject;
    let mut active = Active::start(
        |schedule, emit, _, _| {
            assert!(matches!(schedule, Schedule::ThreeWay));
            let mut rows = complete([0, 0, 0]);
            rows[0].visited = 32;
            let mut b = Builder::lab();
            for _ in 0..32 {
                b.add_file(1, 0).unwrap();
            }
            for i in [2, 0, 1] {
                emit(Some((i, rows[i])));
            }
            b.finish_report(rows)
        },
        Schedule::default(),
    )
    .unwrap();
    let snapshot = loop {
        let handle = HANDLE(active.event.as_raw_handle());
        // SAFETY: active owns the event and no window needs pumping in this test.
        assert_eq!(unsafe { WaitForSingleObject(handle, 3000) }, WAIT_OBJECT_0);
        if let Update::Ready(snapshot) = active.job.poll().unwrap() {
            break snapshot;
        }
    };
    REPORT.with_borrow_mut(|r| *r = Some(Rc::new(Report::new(snapshot).unwrap())));
    PREVIEW.set(Preview {
        slow_start: false,
        attempt: 3,
        visited: 8192,
        rows: [Size::Complete(100); 3],
    });
    STATE.set(View {
        folder: Some(1),
        row: 2,
        light: true,
        report: true,
        largest_first: true,
    });
    assert!(matches!(
        begin_refresh(LabLevel::ROOT).0,
        Schedule::Refresh([false, true, true])
    ));
    assert!(REPORT.with_borrow(Option::is_none));
    assert!(matches!(
        begin_refresh(LabLevel::ROOT).0,
        Schedule::ThreeWay
    ));
    assert_eq!(test_preview(), Preview::default());
    let v = STATE.get();
    assert!(v.light && v.report && !v.largest_first);
    assert_eq!((v.folder, v.row), (None, 0));
}
#[test]
fn native_report_paints_proportional_bars_on_memory_bitmap() {
    let mut b = Builder::lab();
    b.add_file(1, 2048).unwrap();
    b.add_file(2, 8192).unwrap();
    let r = Report::new(b.finish(complete([2048, 8192, 0])).unwrap()).unwrap();
    assert!(r.by_size.iter().all(|index| index.get().is_none()));
    // SAFETY: local memory DC with a 32-bit DIB. No screen pixels or
    // Explorer windows are accessed. Restore the DC before cleanup.
    unsafe {
        let dc = CreateCompatibleDC(None);
        assert!(!dc.is_invalid());
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = 600;
        info.bmiHeader.biHeight = -338;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut pixels = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0).unwrap();
        let previous = SelectObject(dc, bmp.into());
        let selected =
            || [OBJ_FONT, OBJ_PEN, OBJ_BRUSH, OBJ_BITMAP].map(|kind| GetCurrentObject(dc, kind));
        let initial = selected();
        let canvas = Canvas::new(dc, 96).unwrap();
        let mut actual = vec![];
        for light in [false, true] {
            let area = canvas.rect(0, 0, 600, 338);
            canvas.table(
                area,
                View {
                    report: true,
                    light,
                    ..View::default()
                },
                None,
                None,
            );
            assert_eq!(
                GetPixel(dc, 385, 127),
                color(if light { 0xf9f3f5 } else { 0x30292f })
            );
            canvas.table(
                area,
                View {
                    report: true,
                    light,
                    ..View::default()
                },
                None,
                Some(&r),
            );
            assert_eq!(
                GetPixel(dc, 385, 127),
                color(if light { 0xf0dfe3 } else { 0x49343b })
            );
            canvas.table(
                canvas.rect(0, 0, 600, 338),
                View {
                    report: true,
                    largest_first: true,
                    light,
                    ..View::default()
                },
                None,
                Some(&r),
            );
            for (x, y) in [(385, 127), (450, 127), (360, 175), (385, 175), (360, 223)] {
                actual.push(GetPixel(dc, x, y));
            }
        }
        assert!(!canvas.failed.get());
        assert_eq!(
            canvas
                .fonts
                .iter()
                .filter(|font| font.get().is_some())
                .count(),
            4
        );
        drop(canvas);
        assert_eq!(selected(), initial);

        // Force a failed transfer after a valid frame. The report must remove
        // both old bars even if the second copy never reaches the destination.
        reset_view();
        let view = View {
            report: true,
            ..View::default()
        };
        let area = RECT {
            right: 600,
            bottom: 338,
            ..RECT::default()
        };
        REPORT.with_borrow_mut(|current| *current = Some(Rc::new(r)));
        let mut copied = false;
        present(dc, area, 96, view, |src| {
            copied = true;
            BitBlt(dc, 0, 0, 600, 338, Some(src), 0, 0, SRCCOPY).is_ok()
        });
        assert!(copied);
        assert_eq!(GetPixel(dc, 360, 127), color(0xce7485));
        assert_eq!(GetPixel(dc, 360, 175), color(0xce7485));
        reset_view();
        NOTICE.with_borrow_mut(|n| {
            *n = Some(Rc::new(Notice::stopped("tree membership changed").unwrap()))
        });
        let mut refused = false;
        present(dc, area, 96, view, |_| {
            refused = true;
            false
        });
        assert!(refused);
        assert_eq!(GetPixel(dc, 360, 127), color(0x30292f));
        assert_eq!(GetPixel(dc, 360, 175), color(0x1d1c20));
        assert_eq!(selected(), initial);
        present(dc, area, 0, view, |_| panic!("invalid DPI reached copy"));
        assert_eq!(GetPixel(dc, 360, 127), color(0));
        assert_eq!(selected(), initial);
        reset_view();
        println!("LAB_PAINT fonts=4 restored=true refused_copy=true stale_bars=0");
        SelectObject(dc, previous);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        assert_eq!(
            actual,
            [
                0xce7485, 0x49343b, 0xce7485, 0x49343b, 0x49343b, 0x993f55, 0xf0dfe3, 0x993f55,
                0xf0dfe3, 0xf0dfe3
            ]
            .map(color)
        );
    }
}

#[test]
fn large_dpi_frames_draw_directly_and_restore_the_target() {
    let bounds = |right, bottom| RECT {
        right,
        bottom,
        ..RECT::default()
    };
    assert!(can_buffer(bounds(1024, 1024)));
    assert!(!can_buffer(bounds(1024, 1025)));
    assert!(!can_buffer(bounds(i32::MAX, i32::MAX)));
    assert!(!can_buffer(bounds(0, 100)));
    assert!(!can_buffer(bounds(100, -1)));
    // SAFETY: the target is an in-memory bitmap owned by this test thread.
    unsafe {
        let dc = CreateCompatibleDC(None);
        assert!(!dc.is_invalid());
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = 1800;
        info.bmiHeader.biHeight = -1014;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut ptr = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut ptr, None, 0).unwrap();
        let old = SelectObject(dc, bmp.into());
        assert!(!old.is_invalid());
        let font = GetCurrentObject(dc, OBJ_FONT);
        for i in 0..32 {
            let light = i % 2 == 0;
            present(
                dc,
                bounds(1800, 1014),
                288,
                View {
                    light,
                    ..View::default()
                },
                |_| panic!("unexpected buffer"),
            );
            assert_eq!(
                GetPixel(dc, 3 * 385, 3 * 127),
                color(if light { 0x993f55 } else { 0xce7485 })
            );
            assert_eq!(GetCurrentObject(dc, OBJ_FONT), font);
        }
        SelectObject(dc, old);
        assert!(DeleteObject(bmp.into()).as_bool());
        assert!(DeleteDC(dc).as_bool());
        println!("LAB_PAINT dpi=288 frames=32 extra_bitmaps=0");
    }
}

#[test]
fn native_cancel_while_worker_is_blocked() {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };
    static ACK: AtomicBool = AtomicBool::new(false);
    fn stalled(
        _: Schedule,
        _: &mut dyn FnMut(folder_meter::progress::Change),
        stop: &AtomicBool,
        _: &mut dyn FnMut(u32),
    ) -> folder_meter::binding::Check<folder_meter::snapshot::Outcome> {
        let start = Instant::now();
        while !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        ACK.store(stop.load(Ordering::Acquire), Ordering::Release);
        Err("worker stopped")
    }
    // SAFETY: our own invisible STATIC window. No sent input, foreign windows
    // or disk access. A blocking loop would see the worker error instead.
    unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("cancel test"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        PostMessageW(Some(h), WM_KEYDOWN, WPARAM(27), LPARAM(0)).unwrap();
        let result = message_loop(h, Some((stalled, LabLevel::ROOT)));

        result.unwrap();
        assert!(!IsWindow(Some(h)).as_bool());
        let start = Instant::now();
        while !ACK.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(ACK.load(Ordering::Acquire));
    }
}

#[test]
fn summary_never_turns_skips_into_zero_or_full_width() {
    let mut rows = complete([0, 8192, 2048]);
    rows[0] = Reading {
        size: Size::Partial(0),
        skipped: 2,
        visited: 3,
        denied: 1,
        hard_links: 1,
    };
    let n = Notice::summary(rows).unwrap();
    assert_eq!(n.data.labels[0], "Частично");
    assert!(!n.details[0].contains("0 Б"));
    assert!(n.details[0].contains("Нет доступа 1"));
    assert!(n.hint.contains("Жёсткие ссылки учтены по именам"));
    assert!(n.hint.starts_with('≈'));
    assert!(n.details[0].contains("Исключено 1"));
    assert!(n.data.level.bar(0, 100).is_none());
    let bar = n.data.level.bar(1, 100).unwrap();
    assert!(bar.approximate);
    assert_eq!(bar.pixels, 80);
    rows[2].size = Size::Denied;
    let n = Notice::summary(rows).unwrap();
    assert_eq!(n.data.labels[2], "Нет доступа");
    assert!(n.data.level.bar(1, 100).is_none());
    let failed = Notice::stopped("access denied").unwrap();
    assert!(failed.data.labels.iter().all(|label| label == "—"));
    assert!(failed.details[0].contains("Нет доступа"));
    for reason in [
        "tree membership changed",
        "lab replaced",
        "measurement root changed",
    ] {
        let stopped = Notice::stopped(reason).unwrap();
        for i in 0..3 {
            assert_eq!(stopped.data.labels[i], "—");
            assert!(stopped.details[i].contains("F5"));
            assert!(stopped.data.level.bar(i, 100).is_none());
        }
    }
}

#[test]
fn report_sorts_only_the_current_level_and_reuses_it_until_refresh() {
    let mut b = Builder::lab();
    for n in 3..folder_meter::snapshot::MAX_FOLDERS {
        let id = b
            .enter(1, &n.to_string().encode_utf16().collect::<Vec<_>>())
            .unwrap();
        b.add_file(id, u64::from(n == 4)).unwrap();
    }
    let report = Report::new(b.finish(complete([1, 0, 0])).unwrap()).unwrap();
    let mut v = View {
        report: true,
        ..View::default()
    };
    report.input(&mut v, 13);
    assert_eq!(report.child(v, 0), Some(4));
    assert!(report.by_size.iter().all(|index| index.get().is_none()));
    report.input(&mut v, 83);
    assert_eq!(report.child(v, 0), Some(5));
    assert_eq!(report.child(v, v.row), Some(4));
    let order = report.order(v).as_ptr();
    report.input(&mut v, 83);
    report.input(&mut v, 83);
    assert_eq!(order, report.order(v).as_ptr());
    assert_eq!(
        report
            .by_size
            .iter()
            .filter(|index| index.get().is_some())
            .count(),
        1
    );
    println!(
        "LAB_LAZY folders={} sorted_levels=1",
        report.snapshot.folders().len() - 1
    );
}

#[test]
fn root_shortcut_restores_sorted_branch_without_sorting_ancestors() {
    let mut b = Builder::lab();
    let mut id = 2;
    for _ in 1..20 {
        id = b
            .enter(id, &"FM-Dis".encode_utf16().collect::<Vec<_>>())
            .unwrap();
    }
    b.add_file(id, 16384).unwrap();
    let r = Report::new(b.finish(complete([0, 16384, 0])).unwrap()).unwrap();
    let mut v = View {
        report: true,
        row: 1,
        ..View::default()
    };
    for depth in 1..=20 {
        r.input(&mut v, 13);
        assert_eq!(r.current(v).depth(), depth);
    }
    r.input(&mut v, 83);
    r.input(&mut v, 72);
    assert_eq!(v.folder, None);
    assert!(v.largest_first);
    assert_eq!(v.row, 0);
    assert_eq!(r.child(v, v.row), Some(2));
    assert_eq!(r.current(v).depth(), 0);
    assert!(
        r.by_size
            .iter()
            .enumerate()
            .all(|(i, cell)| i == 0 || i == id || cell.get().is_none())
    );
    r.input(&mut v, 72);
    assert_eq!(r.child(v, v.row), Some(2));
    r.input(&mut v, 13);
    assert_eq!(r.current(v).depth(), 1);
    r.input(&mut v, 8);
    assert_eq!(r.child(v, v.row), Some(2));
}

#[test]
fn nested_start_never_uses_root_values_or_an_old_folder_id() {
    let level = LabLevel::new(1).unwrap();
    let preview = Preview {
        visited: 256,
        rows: [Size::Complete(8192); 3],
        ..Preview::default()
    };
    let (Update::Waiting(masked), None) = select_start(Update::Waiting(preview), level) else {
        panic!("preview");
    };
    assert_eq!(masked.rows, [Size::Pending; 3]);
    assert_eq!(masked.visited, 256);
    assert!(matches!(
        select_start(Update::Summary(complete([0; 3])), level),
        (Update::Stopped("incomplete lab level"), None)
    ));
    let missing = Builder::lab().finish(complete([0; 3])).unwrap();
    assert!(matches!(
        select_start(Update::Ready(missing), level),
        (Update::Stopped("lab level mismatch"), None)
    ));
    let mut b = Builder::lab();
    for name in NAMES.into_iter().rev() {
        b.enter(2, &name.encode_utf16().collect::<Vec<_>>())
            .unwrap();
    }
    let snapshot = b.finish(complete([0; 3])).unwrap();
    let (Update::Ready(snapshot), folder) = select_start(Update::Ready(snapshot), level) else {
        panic!("snapshot");
    };
    let r = Report::new(snapshot).unwrap();
    let mut v = View {
        folder,
        report: true,
        ..View::default()
    };
    assert_eq!(r.current(v).depth(), 1);
    assert_eq!(r.current(v).name(), NAMES[1]);
    r.input(&mut v, 8);
    assert_eq!((v.folder, v.row), (None, 1));
}

#[test]
fn nested_launch_never_reuses_root_priority() {
    let report = Report::new(Builder::lab().finish(complete([0, 0, 0])).unwrap()).unwrap();
    REPORT.with_borrow_mut(|r| *r = Some(Rc::new(report)));
    assert!(matches!(
        begin_refresh(LabLevel::new(1).unwrap()).0,
        Schedule::ThreeWay
    ));
    assert!(REPORT.with_borrow(Option::is_none));
}

#[test]
fn refresh_keeps_the_named_row_after_sort_and_node_order_change() {
    fn make_report(order: [usize; 3], sizes: [u64; 3]) -> Report {
        let mut b = Builder::lab();
        for key in order {
            let id = b
                .enter(2, &NAMES[key].encode_utf16().collect::<Vec<_>>())
                .unwrap();
            b.add_file(id, sizes[key]).unwrap();
        }
        let bytes = sizes.map(u128::from).into_iter().sum();
        Report::new(b.finish(complete([0, bytes, 0])).unwrap()).unwrap()
    }
    let level = LabLevel::new(1).unwrap();
    let first = make_report([2, 0, 1], [1, 2, 9]);
    let v = View {
        folder: Some(2),
        row: 0,
        largest_first: true,
        report: true,
        light: true,
    };
    assert_eq!(first.child(v, v.row), Some(4));
    assert!(Focus::remember(&first, LabLevel::ROOT, v).is_none());
    REPORT.with_borrow_mut(|r| *r = Some(Rc::new(first)));
    STATE.set(v);
    let (schedule, hint) = begin_refresh(level);
    assert!(matches!(schedule, Schedule::ThreeWay));
    assert!(REPORT.with_borrow(Option::is_none));
    assert_eq!(PREVIEW.get().rows, [Size::Pending; 3]);

    let next = make_report([1, 0, 2], [12, 7, 3]);
    let mut after = View {
        folder: Some(2),
        ..STATE.get()
    };
    hint.unwrap().restore(&next, level, &mut after);
    assert!(after.light && after.largest_first);
    assert_eq!(after.row, 2);
    let child = next.child(after, after.row).unwrap();
    assert_eq!(child, 6);
    assert_eq!(next.snapshot.folders()[child].name(), NAMES[2]);
    assert_eq!(next.snapshot.folders()[child].total(), 3);

    let mut root = View {
        folder: None,
        row: 1,
        ..after
    };
    let saved = Focus::remember(&next, LabLevel::ROOT, root).unwrap();
    let mut b = Builder::lab();
    b.add_file(1, 100).unwrap();
    b.add_file(2, 1).unwrap();
    let fresh = Report::new(b.finish(complete([100, 1, 0])).unwrap()).unwrap();
    root.row = 0;
    saved.restore(&fresh, LabLevel::ROOT, &mut root);
    assert_eq!(fresh.child(root, root.row), Some(1));
    reset_view();
}
