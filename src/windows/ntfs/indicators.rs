//! Test-only NTFS → GDI check. No real window, screen or Shell calls.
use super::{tests::Fixture, *};
use folder_meter::{
    binding::{Bounds, Header, Layout, Row, RuntimeId, Shell, SizeCell, Trial},
    lab::{IndicatorSource, LabLevel},
    overlay::{Frame as ViewFrame, Plan},
    snapshot::Snapshot,
};
use std::{fs, io::Write};

fn layout(order: [usize; 3]) -> (Shell, Layout) {
    let area = Bounds {
        left: -600,
        top: -40,
        right: 0,
        bottom: 120,
    };
    let mut origins = [(0, 0); 3];
    let mut rows = Vec::new();
    for (row, slot) in order.into_iter().enumerate() {
        let top = 40 * row as i32;
        let rect = Bounds {
            top,
            bottom: top + 40,
            ..area
        };
        origins[slot] = (-580, top + 5);
        rows.push(Row {
            id: RuntimeId::new(&[2, slot as i32]).unwrap(),
            name: NAMES[slot].into(),
            rect,
            sizes: vec![SizeCell {
                id: RuntimeId::new(&[3, slot as i32]).unwrap(),
                rect: Bounds { left: -300, ..rect },
                empty: true,
            }],
        });
    }
    // UIA collection order is deliberately independent of the screen order.
    rows.reverse();
    let headers = vec![
        Header {
            id: RuntimeId::new(&[1, 0]).unwrap(),
            rect: Bounds {
                bottom: 0,
                right: -300,
                ..area
            },
            size_label: false,
        },
        Header {
            id: RuntimeId::new(&[1, 1]).unwrap(),
            rect: Bounds {
                bottom: 0,
                left: -300,
                ..area
            },
            size_label: true,
        },
    ];
    (
        Shell {
            level: folder_meter::lab::LabLevel::ROOT,
            view: 2,
            bounds: area,
            columns: 2,
            size_column: 1,
            origins,
        },
        Layout { headers, rows },
    )
}

const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

fn test_frame(level: LabLevel, order: [usize; 3]) -> (ViewFrame, Trial) {
    let (mut shell, ui) = layout(order);
    shell.level = level;
    let mut trial = Trial::default();
    let frame = observe(&mut trial, shell, ui, Duration::ZERO).unwrap();
    (frame, trial)
}

fn observe(trial: &mut Trial, shell: Shell, ui: Layout, elapsed: Duration) -> Check<ViewFrame> {
    let cells = trial.accept(shell.clone(), &shell, ui.clone(), &ui, elapsed)?;
    Ok(ViewFrame {
        level: shell.level,
        window: 1,
        pid: 1,
        born: 1,
        view: shell.view,
        rect: shell.bounds,
        viewport: shell.bounds,
        row_spans: ui.row_spans()?,
        dpi: 96,
        cells,
    })
}

fn check_pixels(pixels: &[u32], p: Plan, order: [usize; 3], light: bool, widths: [usize; 3]) {
    let (fill, track) = if light {
        (0xff993f55, 0xfff0dfe3)
    } else {
        (0xffce7485, 0xff49343b)
    };
    assert_eq!(p.track, 112);
    for (row, slot) in order.into_iter().enumerate() {
        let start = (40 * row + 20) * p.width as usize + p.padding as usize;
        for x in 3..109 {
            assert_eq!(
                pixels[start + x],
                if x < widths[slot] { fill } else { track }
            );
        }
    }
}

// Historical snapshot only. Use independent handle allocations for expected
// pixels and the selected snapshot children for input to the rasterizer.
pub(super) fn verify_nested(snapshot: &Snapshot, allocated: &[u128]) {
    let mut rendered = 0;
    let mut rejected = 0;
    for (depth, &local) in allocated.iter().enumerate() {
        let level = LabLevel::new(depth as u8).unwrap();
        for target in 0..allocated.len() {
            if target == depth {
                continue;
            }
            let (wrong, _) = test_frame(LabLevel::new(target as u8).unwrap(), ORDERS[0]);
            assert_eq!(
                crate::raster::paint(
                    &wrong,
                    false,
                    IndicatorSource::Snapshot(level, snapshot),
                    |_, _, _| panic!("mismatched frame published"),
                ),
                Err("wrong measurement parent")
            );
            rejected += 1;
        }
        let (_, children) = level.resolve(snapshot).unwrap();
        let sizes = children.map(|id| snapshot.folders()[id].total());
        let below = allocated[depth + 1..].iter().sum::<u128>();
        let expected = [0, below, local];
        assert_eq!(sizes, expected);
        let total = local + below;
        let widths = expected.map(|n| ((112 * n + total / 2) / total) as usize);
        for order in ORDERS {
            let (frame, _) = test_frame(level, order);
            for light in [false, true] {
                crate::raster::paint(
                    &frame,
                    light,
                    IndicatorSource::Snapshot(level, snapshot),
                    |_, plan, pixels| {
                        check_pixels(pixels, plan, order, light, widths);
                        Ok(())
                    },
                )
                .unwrap();
                rendered += 1;
            }
        }
    }
    assert_eq!(rejected, allocated.len() * (allocated.len() - 1));
    println!("LAB_PARENT mismatched={rejected} published=0");
    assert_eq!(rendered, allocated.len() * 12);
    println!(
        "LAB_NESTED levels={} frames={rendered} rows={}",
        allocated.len(),
        rendered * 3
    );
}

/// Never start another traversal to fill an invalid or partial result.
fn paint_live(
    s: &mut Session<'_>,
    frame: &ViewFrame,
    light: bool,
    inspect: impl FnOnce(&[u32], folder_meter::overlay::Plan),
) -> Check<()> {
    if frame.level != folder_meter::lab::LabLevel::ROOT {
        return Err("wrong measurement parent");
    }
    let rows = s.cached()?.ok_or("no complete result")?;
    crate::raster::paint(
        frame,
        light,
        IndicatorSource::Roots(&rows),
        |_, plan, pixels| {
            s.boundary()?;
            inspect(pixels, plan);
            Ok(())
        },
    )
}

#[test]
fn cached_sizes_are_revoked_even_when_original_name_is_restored() {
    let f = Fixture::create("warmrename");
    let root = f.handle();
    let (mut session, rows) = cold(&root, None, None, |_| {}).unwrap();
    assert_eq!(session.cached().unwrap(), Some(rows));
    let path = f.branch(0);
    let saved = path.with_file_name("previous");
    fs::rename(&path, &saved).unwrap();
    fs::create_dir(&path).unwrap();
    let event = session.watch.wait(2000);
    fs::remove_dir(&path).unwrap();
    fs::rename(&saved, &path).unwrap();
    assert_eq!(event, Err(super::super::watch::MEMBERSHIP));
    assert!(session.cached().is_err());
    assert_eq!(session.cached(), Err("session revoked"));
    drop(session);
    let (_, fresh) = cold(&root, None, None, |_| {}).unwrap();
    assert_eq!(fresh, rows);
    println!("LAB_IDENTITY restored=true stale_hits=0 fresh_scan=true");
}

#[test]
fn measured_bars_follow_identity_and_stop_after_mutation_or_cancel() {
    let mut f = Fixture::create("indicators");
    let nested = f.dir(&f.branch(0), "child");
    let path = nested.join("one.bin");
    let one = f.write(path.clone(), 4096);
    let mut three = 0;
    for n in 0..3 {
        three += f.write(f.branch(1).join(format!("part{n}.bin")), 4096);
    }
    assert!(one > 0);
    assert_eq!(three, 3 * one);
    let root = f.handle();
    let stop = AtomicBool::new(false);
    let mut last = None;
    let (mut session, rows) = cold_with(
        &root,
        None,
        &stop,
        Schedule::default(),
        None,
        &mut |_| {},
        |_| {},
    )
    .unwrap();
    assert_eq!(
        rows.map(|r| r.size),
        [
            Size::Complete(one),
            Size::Complete(three),
            Size::Complete(0)
        ]
    );
    for order in ORDERS {
        let (frame, mut trial) = test_frame(LabLevel::ROOT, order);
        for light in [false, true] {
            paint_live(&mut session, &frame, light, |pixels, p| {
                check_pixels(pixels, p, order, light, [28, 84, 0]);
            })
            .unwrap();
        }
        let mut sorted = order;
        sorted.swap(0, 1);
        let (changed, ui) = layout(sorted);
        assert!(
            trial
                .accept(changed.clone(), &changed, ui.clone(), &ui, Duration::ZERO)
                .is_err()
        );
        last = Some(frame);
    }
    let frame = last.unwrap();
    let child = ViewFrame {
        level: folder_meter::lab::LabLevel::new(1).unwrap(),
        ..frame
    };
    assert_eq!(
        paint_live(&mut session, &child, false, |_, _| panic!(
            "root sizes in child"
        )),
        Err("wrong measurement parent")
    );
    let mut writer = fs::OpenOptions::new().append(true).open(path).unwrap();
    writer.write_all(&[1; 8192]).unwrap();
    drop(writer);
    assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
    assert!(paint_live(&mut session, &frame, false, |_, _| panic!("stale")).is_err());
    assert_eq!(session.cached(), Err("session revoked"));
    drop(session);
    let (mut fresh, _) = cold_with(
        &root,
        None,
        &stop,
        Schedule::default(),
        None,
        &mut |_| {},
        |_| {},
    )
    .unwrap();
    stop.store(true, Ordering::Release);
    assert_eq!(
        paint_live(&mut fresh, &frame, false, |_, _| panic!("cancelled")),
        Err("scan cancelled")
    );
    assert_eq!(fresh.cached(), Err("session revoked"));
    println!("LAB_INDICATORS ntfs=true permutations=6 frames=12 stale=0 cancelled=0");
}

#[test]
fn nested_prepared_frame_does_not_escape_after_watch_or_object_change() {
    let mut f = Fixture::create("prepared");
    let parent = f.branch(1);
    let dirs = NAMES.map(|name| f.dir(&parent, name));
    let path = dirs[2].join("prepared.bin");
    let bytes = f.write(path.clone(), 8192);
    assert!(bytes > 0);
    let root = f.handle();
    let level = LabLevel::new(1).unwrap();
    let (frame, _) = test_frame(level, [2, 0, 1]);
    let stop = AtomicBool::new(false);
    let prepare = || {
        let mut builder = Builder::lab();
        let (session, rows) = cold_with(
            &root,
            None,
            &stop,
            Schedule::default(),
            Some(&mut builder),
            &mut |_| {},
            |_| {},
        )
        .unwrap();
        let snapshot = builder.finish(rows).unwrap();
        let (_, ids) = frame.level.resolve(&snapshot).unwrap();
        let sizes = ids.map(|id| snapshot.folders()[id].total());
        assert_eq!(sizes, [0, 0, bytes]);
        crate::raster::paint(
            &frame,
            false,
            IndicatorSource::Snapshot(level, &snapshot),
            |_, plan, pixels| {
                check_pixels(pixels, plan, [2, 0, 1], false, [0, 0, 112]);
                Ok(())
            },
        )
        .unwrap();
        (session, sizes)
    };

    let (session, sizes) = prepare();
    ITEM_OPENS.set(0);
    assert_eq!(session.finish(sizes), Ok(sizes));
    assert_eq!(ITEM_OPENS.get(), 0);

    let (session, sizes) = prepare();
    stop.store(true, Ordering::Release);
    assert_eq!(session.finish(sizes), Err("scan cancelled"));
    stop.store(false, Ordering::Release);

    // Restore the same directory before committing the prepared result.
    let (session, sizes) = prepare();
    let saved = parent.join("saved");
    fs::rename(&dirs[2], &saved).unwrap();
    fs::create_dir(&dirs[2]).unwrap();
    let event = session.watch.wait(2000);
    fs::remove_dir(&dirs[2]).unwrap();
    fs::rename(&saved, &dirs[2]).unwrap();
    assert_eq!(event, Err(super::super::watch::MEMBERSHIP));
    assert!(session.finish(sizes).is_err());

    // Force the last-poll/CancelIoEx race without sleeping or mocking I/O.
    let (session, _) = prepare();
    session.boundary().unwrap();
    let mut writer = fs::OpenOptions::new().append(true).open(path).unwrap();
    writer.write_all(&[1; 4096]).unwrap();
    drop(writer);
    assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
    assert_eq!(session.watch.finish(), Err("change at watch shutdown"));
    println!(
        "LAB_PREPARED nested=1 stable=ok reopen_files=0 cancelled=rejected restored=rejected late_write=rejected"
    );
}

// A second modeled Shell/UIA observation of the same view. The renderer
// never inspects Explorer. Both checks use the same persistent Trial.
fn confirm_view(
    inbox: &mut folder_meter::lab::delivery::Inbox,
    trial: &mut Trial,
    frame: &ViewFrame,
    shell: Shell,
    ui: Layout,
    capture: Instant,
    start: Duration,
) -> Check<()> {
    let elapsed = capture.elapsed().saturating_sub(start);
    let result = observe(trial, shell, ui, elapsed).and_then(|next| {
        if !folder_meter::overlay::renew_layer(
            frame,
            &next,
            Duration::ZERO,
            start,
            capture.elapsed(),
        )? {
            return Err("view check expired");
        }
        Ok(())
    });
    if result.is_err() {
        inbox.cancel();
    }
    result
}

#[test]
fn native_approval_cannot_restore_an_invalidated_view() {
    use folder_meter::lab::delivery::Inbox;
    let mut f = Fixture::create("approved-view");
    f.write(f.branch(0).join("initial.bin"), 4096);
    let root = f.handle();
    let level = LabLevel::ROOT;
    let mut builder = Builder::lab();
    let (session, rows) = cold(&root, None, Some(&mut builder), |_| {}).unwrap();
    let snapshot = builder.finish(rows).unwrap();
    let clock = Instant::now();
    let mut inbox = Inbox::new(1).unwrap();
    let request = inbox.begin(level, clock).unwrap();
    let message = request.reply(&snapshot).unwrap();
    let prepared = inbox.stage(&message, Instant::now()).unwrap().unwrap();
    let order = ORDERS[0];
    let capture = Instant::now();
    let (frame, mut trial) = test_frame(level, order);
    crate::raster::paint(
        &frame,
        false,
        IndicatorSource::Delivered(&prepared),
        |_, _, _| {
            let approval = session.finish(request.approval(&message, &prepared.receipt()?)?)?;
            let (shell, mut ui) = layout(order);
            let restored = ui.clone();
            ui.rows[1].sizes[0].id = RuntimeId::new(&[4, 99])?;
            let mut check = |trial: &mut Trial, ui| {
                confirm_view(
                    &mut inbox,
                    trial,
                    &frame,
                    shell.clone(),
                    ui,
                    capture,
                    capture.elapsed(),
                )
            };
            assert_eq!(
                check(&mut trial, ui),
                Err("layout changed between confirmations")
            );
            assert_eq!(check(&mut trial, restored), Err("view revoked"));
            assert_eq!(
                inbox.commit(&prepared, &approval, level, Instant::now()),
                Err("no current request")
            );
            Ok(())
        },
    )
    .unwrap();
    drop(root);
    f.close_and_check();
    println!("LAB_VIEW_COMMIT same_cells=true replaced=blocked restored=blocked approval=revoked");
}

// The renderer runs in a second copy of this test binary. Its private
// pipes carry a request, totals, a receipt and the final approval.
// Neither the release CLI nor Explorer accepts pipe data.
#[test]
fn native_private_pipe_delivers_only_a_complete_nested_snapshot() {
    use crate::helper::{self, Role};
    use folder_meter::lab::delivery::{Inbox, REQUEST, RESPONSE, Request};
    use std::io::Read;
    let level = LabLevel::new(1).unwrap();
    match helper::role() {
        Role::Supervisor => return helper::supervise(),
        Role::Controller => (),
        Role::OwnerExit => helper::leave_stalled_renderer(),
        Role::Stall => {
            helper::check_policy();
            std::io::stderr().write_all(&[1]).unwrap();
            std::thread::sleep(Duration::from_secs(15));
            return;
        }
        Role::Render => {
            helper::check_policy();
            let mut inbox = Inbox::new(u64::from(std::process::id())).unwrap();
            let request = inbox.begin(level, Instant::now()).unwrap();
            std::io::stderr()
                .lock()
                .write_all(&request.encode().unwrap())
                .unwrap();
            let mut message = [0; RESPONSE];
            let mut input = std::io::stdin().lock();
            if let Err(e) = input.read_exact(&mut message) {
                assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
                println!("LAB_PIPE_CLOSED");
                return;
            }
            let prepared = inbox.stage(&message, Instant::now()).unwrap().unwrap();
            let order = [1, 2, 0];
            let capture = Instant::now();
            let (frame, mut trial) = test_frame(level, order);
            let mut committed = false;
            crate::raster::paint(
                &frame,
                false,
                IndicatorSource::Delivered(&prepared),
                |_, plan, pixels| {
                    check_pixels(pixels, plan, order, false, [28, 0, 84]);
                    // Only this isolated test renderer waits. No window is shown.
                    std::io::stderr().write_all(&prepared.receipt()?).unwrap();
                    let mut approval = [0; RESPONSE];
                    if let Err(e) = input.read_exact(&mut approval) {
                        assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof);
                        inbox.cancel();
                    } else if input.read(&mut [0]).unwrap() != 0 {
                        inbox.cancel();
                    } else {
                        // A fresh numeric approval cannot renew old coordinates.
                        let start = capture.elapsed();
                        let (mut shell, ui) = layout(order);
                        shell.level = level;
                        if confirm_view(&mut inbox, &mut trial, &frame, shell, ui, capture, start)
                            .is_ok()
                        {
                            committed = inbox
                                .commit(&prepared, &approval, frame.level, Instant::now())
                                .is_ok();
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
            if committed {
                assert!(inbox.stage(&message, Instant::now()).unwrap().is_none());
                println!("LAB_PIPE_RENDERED");
            } else {
                println!("LAB_PIPE_REVOKED");
            }
            return;
        }
    }

    let start = || {
        let child = helper::launch(false);
        let packet = child.packet::<REQUEST>();
        let request = Request::decode(&packet).unwrap();
        let expected = Inbox::new(u64::from(child.id))
            .unwrap()
            .begin(level, Instant::now())
            .unwrap();
        assert_eq!(expected, request, "unexpected fixture request");
        (child, request)
    };

    for partial in [&[][..], &[0; RESPONSE - 1]] {
        let (child, _) = start();
        let log = helper::finish(child, partial);
        assert!(
            log.contains("LAB_PIPE_CLOSED") && !log.contains("LAB_PIPE_RENDERED"),
            "{log}"
        );
    }

    let mut f = Fixture::create("pipe");
    let parent = f.branch(1);
    let dirs = NAMES.map(|name| f.dir(&parent, name));
    let one = f.write(dirs[0].join("first.bin"), 4096);
    let mut three = 0;
    for i in 0..3 {
        three += f.write(dirs[2].join(format!("part{i}.bin")), 4096);
    }
    assert!(one > 0);
    assert_eq!(three, 3 * one);
    let root = f.handle();
    let (mut guard, ticket) = helper::recover_stalled();
    // The scan remains watched until the renderer has finished its private
    // bitmap. A failed final check closes the pipe without a usable approval.
    #[derive(Debug, PartialEq, Eq)]
    enum Case {
        Stable,
        Cancel,
        Restore,
        Missing,
        Short,
        Wrong,
        Extra,
        Write,
    }
    for case in [
        Case::Stable,
        Case::Cancel,
        Case::Restore,
        Case::Missing,
        Case::Short,
        Case::Wrong,
        Case::Extra,
        Case::Write,
    ] {
        let (mut child, request) = start();
        let stop = AtomicBool::new(false);
        let mut builder = Builder::lab();
        let (session, rows) = cold_with(
            &root,
            None,
            &stop,
            Schedule::default(),
            Some(&mut builder),
            &mut |_| {},
            |_| {},
        )
        .unwrap();
        let snapshot = builder.finish(rows).unwrap();
        let response = request.reply(&snapshot).unwrap();
        let receipt = child.prepare(&response);
        let approval = request.approval(&response, &receipt).unwrap();
        match case {
            Case::Cancel => stop.store(true, Ordering::Release),
            Case::Restore => {
                let saved = parent.join("saved");
                fs::rename(&dirs[2], &saved).unwrap();
                fs::create_dir(&dirs[2]).unwrap();
                let event = session.watch.wait(2000);
                fs::remove_dir(&dirs[2]).unwrap();
                fs::rename(&saved, &dirs[2]).unwrap();
                assert_eq!(event, Err(super::super::watch::MEMBERSHIP));
            }
            Case::Write => {
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(dirs[0].join("first.bin"))
                    .unwrap();
                file.write_all(&[1; 4096]).unwrap();
                drop(file);
                assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
            }
            _ => {}
        }
        let final_check = session.finish(approval);
        let mut reply = match case {
            Case::Cancel | Case::Restore | Case::Write => {
                assert!(final_check.is_err());
                Vec::new()
            }
            _ => final_check.unwrap().to_vec(),
        };
        match case {
            Case::Missing => reply.clear(),
            Case::Short => reply.truncate(RESPONSE - 1),
            Case::Wrong => reply[REQUEST] ^= 1,
            Case::Extra => reply.push(0),
            _ => {}
        }
        if case == Case::Stable {
            assert!(guard.accepts(ticket, helper::active_time()));
        }
        let log = helper::finish(child, &reply);
        if case == Case::Stable {
            assert!(guard.accepts(ticket, helper::active_time()));
            assert!(guard.exited(ticket, helper::active_time(), true));
        }
        assert_eq!(
            log.contains("LAB_PIPE_RENDERED"),
            case == Case::Stable,
            "{case:?} {log}"
        );
        assert_eq!(
            log.contains("LAB_PIPE_REVOKED"),
            case != Case::Stable,
            "{case:?} {log}"
        );
        assert!(!log.contains("LAB_PIPE_CLOSED"));
        println!(
            "LAB_APPROVAL case={case:?} committed={}",
            case == Case::Stable
        );
    }
    // Verify cleanup before signalling success to the supervisor.
    drop(root);
    f.close_and_check();
    println!(
        "LAB_PIPE request={REQUEST} response={RESPONSE} frames=1 duplicate=0 empty=closed partial=closed revoked=7"
    );
}
