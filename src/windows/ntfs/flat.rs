//! Test-only wide directory. Compare every allocation with an independent
//! handle after closing the writer. Retain neither bodies nor a path list.
use super::{tests::Fixture, *};
use std::{fs, io::Write, path::PathBuf};
use windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_END;

const COUNT: u32 = 100_000;

type Detail = (&'static str, Duration, Instant);

// Only the isolated flat test opts in. Record instants on its scanner
// thread and defer all formatting and printing until after the scan.
thread_local! {
    pub(super) static FULL_PAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static MEASURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static PAGE_TIME: std::cell::Cell<Option<(usize, Duration, usize)>> = const { std::cell::Cell::new(None) };
    pub(super) static EXTRA_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TRACE: std::cell::RefCell<Option<Vec<(&'static str, Instant)>>> =
        const { std::cell::RefCell::new(None) };
    static DETAILS: std::cell::RefCell<Option<Vec<Detail>>> =
        const { std::cell::RefCell::new(None) };
}

// Subdivide the wide root only. No path, name, or handle is logged.
pub(super) fn detail(slot: usize) -> impl FnMut(&'static str) {
    let mut previous = (slot == 0 && DETAILS.with_borrow(Option::is_some)).then(Instant::now);
    move |stage| {
        if let Some(start) = previous {
            let now = Instant::now();
            DETAILS.with_borrow_mut(|d| d.as_mut().unwrap().push((stage, now - start, now)));
            previous = Some(now);
        }
    }
}

pub(super) fn mark(stage: &'static str) -> Option<Instant> {
    TRACE.with_borrow_mut(|trace| {
        let events = trace.as_mut()?;
        let now = Instant::now();
        events.push((stage, now));
        Some(now)
    })
}

struct Files {
    dir: PathBuf,
    created: u32,
}
impl Files {
    fn path(&self, n: u32) -> PathBuf {
        self.dir.join(format!("item-{n:06}.bin"))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        for n in 0..self.created {
            let _ = fs::remove_file(self.path(n));
        }
    }
}

pub(super) fn run(hosted: bool) {
    let mut f = Fixture::create("flat");
    let small = f.write(f.branch(1).join("small.bin"), 8192);
    let mut files = Files {
        dir: f.branch(0),
        created: 0,
    };
    let mut expected = 0;
    let data = [23; 4097];
    for n in 0..COUNT {
        let path = files.path(n);
        let mut file = fs::File::create_new(&path).unwrap();
        files.created += 1;
        let len = if n % 8 == 0 { 4097 } else { 2048 };
        file.write_all(&data[..len]).unwrap();
        drop(file);
        expected += Fixture::allocation(&path);
    }
    assert!(expected > 0);
    let root = f.handle();
    let target = hosted.then(|| device().expect("runner drive"));
    let mut refresh = Schedule::default();
    // SAFETY: change only the isolated test thread for these scans.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).unwrap() };
    // Only the initial pass mutates the fixture afterwards. All five
    // measurements of the new state start without an application cache.
    let mut repeats = [[0u128; 5]; 3];
    let mut clean = 0;
    for pass in [
        "flat_first",
        "flat_changed",
        "flat_r2",
        "flat_r3",
        "flat_r4",
        "flat_r5",
    ] {
        TRACE.set(Some(Vec::with_capacity(42)));
        DETAILS.set(Some(Vec::with_capacity(64)));
        MEASURE.set(true);
        let meter = resources::Meter::start();
        let mut outline = Builder::lab();
        let mut small_us = None;
        let mut resets = 0;
        let run = profile::Run::begin();
        let scan_start = run.start;
        let (mut session, rows) = cold(&root, target, Some(&mut outline), |event| match event {
            Some((1, row)) => {
                assert_eq!(row.size, Size::Complete(small));
                let ready = mark("small_result").unwrap();
                small_us = Some(ready.duration_since(scan_start).as_micros());
            }
            Some((0, _)) => assert!(small_us.is_some()),
            None => {
                mark("reset");
                small_us = None;
                resets += 1;
            }
            _ => {}
        })
        .unwrap();
        let report = run.end(COUNT, resets);
        let small_before_wide = matches!(session.first_turns, Schedule::Refresh([false, true, _]));
        let scanned_bytes = expected;
        let scan_us = report.wall.as_micros();
        let small_us = small_us.unwrap();
        let (bytes, read, _) = PAGE_TIME.take().unwrap();
        assert_eq!(rows.map(|r| r.visited), [COUNT, 1, 0]);
        assert_eq!(
            rows.map(|r| r.size),
            [
                Size::Complete(expected),
                Size::Complete(small),
                Size::Complete(0)
            ]
        );
        let start = mark("cache_start").unwrap();
        assert_eq!(
            session.read(|_, _| panic!("revisited tree")).unwrap(),
            (rows, true)
        );
        let end = mark("cache_return").unwrap();
        let cache_us = end.duration_since(start).as_micros();
        let snapshot = outline.finish(rows).unwrap();
        assert_eq!(snapshot.folders().len(), 4);
        for (folder, count) in snapshot.folders().iter().zip([COUNT + 1, COUNT, 1, 0]) {
            assert_eq!(folder.files(), count);
        }
        assert_eq!(snapshot.folders()[1].direct(), expected);
        refresh = snapshot.refresh_schedule();
        drop(snapshot);
        let details = DETAILS.take().unwrap();
        let events = TRACE.take().unwrap();
        let mut hits = [Duration::ZERO; 40];
        if pass == "flat_r5" {
            // Same live observation. Keep extra samples out of the original
            // timing intervals and never revisit a file or a directory page.
            ITEM_OPENS.set(0);
            LISTING_OPENS.set(0);
            PINNED_OPENS.set([0, 0]);
            for hit in &mut hits {
                let t = Instant::now();
                let cached = session.cached().unwrap();
                *hit = t.elapsed();
                assert_eq!(cached, Some(rows));
            }
            assert_eq!(PINNED_OPENS.get(), [0, 40]);
            assert_eq!((ITEM_OPENS.get(), LISTING_OPENS.get()), (0, 0));
        }
        if pass == "flat_first" {
            let path = files.path(COUNT - 1);
            let before = Fixture::allocation(&path);
            let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
            writer.write_all(&data).unwrap();
            drop(writer);
            assert_eq!(session.watch.wait(2000), Err(super::super::watch::CHANGED));
            assert_eq!(
                session.read(|_, _| panic!("stale result")),
                Err(super::super::watch::CHANGED)
            );
            assert_eq!(
                session.read(|_, _| panic!("revoked session")),
                Err("session revoked")
            );
            let after = Fixture::allocation(&path);
            assert!(after > before);
            expected = expected - before + after;
            drop(session);
        } else {
            session.finish(()).unwrap();
        }
        meter.finish(pass, 1);
        if pass == "flat_first" {
            println!("LAB_FLAT stale=false revoked=true");
        }
        report.print(pass);
        println!(
            "LAB_PAGE {pass} attempt=1 request={bytes} ns={}",
            read.as_nanos()
        );
        if pass == "flat_r5" {
            hits.sort_unstable();
            println!(
                "LAB_HITS n=40 wide_reopens=40 listings=0 files=0 min_ns={} median_ns={} p95_ns={} max_ns={}",
                hits[0].as_nanos(),
                (hits[19] + hits[20]).as_nanos() / 2,
                hits[37].as_nanos(),
                hits[39].as_nanos()
            );
        }
        if resets == 0 {
            lifetimes(pass, &details, report.wall, cache_us);
        }
        for (stage, duration, _) in details {
            println!("LAB_ROOT {pass} stage={stage} ns={}", duration.as_nanos());
        }
        let (events, warm) = events.split_at(events.len() - 4);
        assert_eq!(
            warm.iter().map(|e| e.0).collect::<Vec<_>>(),
            ["cache_start", "cache_lookup", "cache_roots", "cache_return"]
        );
        for pair in warm.windows(2) {
            let (stage, end) = pair[1];
            let us = end.duration_since(pair[0].1).as_micros();
            println!("LAB_CACHE {pass} stage={stage} elapsed_us={us}");
        }
        let last = events.rsplit(|e| e.0 == "reset").next().unwrap();
        let stages = last.iter().map(|e| e.0).collect::<Vec<_>>();
        let (setup, scan) = stages.split_at(7);
        assert_eq!(
            setup,
            [
                "session", "volume", "lab", "anchors", "watch", "confirm", "roots"
            ]
        );
        let expected_stages = if small_before_wide {
            [
                "before_small",
                "small_open",
                "small_result",
                "wide_open",
                "wide_first",
            ]
        } else {
            [
                "wide_open",
                "wide_first",
                "before_small",
                "small_open",
                "small_result",
            ]
        };
        assert_eq!(scan, expected_stages);
        println!("LAB_PRIORITY {pass} small_before_wide={small_before_wide}");
        let mut previous = scan_start;
        let mut attempt = 1;
        for &(stage, end) in events {
            let us = end.duration_since(previous).as_micros();
            println!("LAB_PHASE {pass} attempt={attempt} stage={stage} elapsed_us={us}");
            previous = end;
            if stage == "reset" {
                attempt += 1;
            }
        }
        let ready = last.iter().find(|e| e.0 == "small_result").unwrap().1;
        assert_eq!(ready.duration_since(scan_start).as_micros(), small_us);
        println!(
            "LAB_FLAT {pass} files={COUNT} bytes={scanned_bytes} small_us={small_us} scan_us={scan_us} cache_us={cache_us} resets={resets}"
        );
        // A retry is still logged, but must never contribute to a clean series.
        if pass != "flat_first" && resets == 0 {
            for (values, time) in repeats.iter_mut().zip([scan_us, small_us, cache_us]) {
                values[clean] = time;
            }
            clean += 1;
        }
    }
    if clean == 5 {
        for (metric, mut values) in ["scan", "small", "cache"].into_iter().zip(repeats) {
            values.sort_unstable();
            println!(
                "LAB_REPEAT metric={metric} n=5 min_us={} median_us={} max_us={}",
                values[0], values[2], values[4]
            );
        }
    } else {
        println!("LAB_REPEAT incomplete clean={clean}");
    }
    // Independent session after quiet time, no new writes, no cached rows.
    // Avoid another full traversal by cancelling at the first small result.
    std::thread::sleep(Duration::from_secs(2));
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    let mut idle = Session::start(&root, target, &stop).unwrap();
    let setup = start.elapsed().as_micros();
    let mut elapsed = None;
    LISTING_OPENS.set(0);
    let result = idle.read(|slot, row| {
        if slot == 1 {
            elapsed = Some(start.elapsed().as_micros());
            assert_eq!(row.size, Size::Complete(small));
            stop.store(true, Ordering::Release);
        }
    });
    assert_eq!(result, Err("scan cancelled"));
    assert!(idle.confirmed.iter().all(Option::is_none));
    println!(
        "LAB_PRIORITY idle_ms=2000 setup_us={setup} small_us={} listings={}",
        elapsed.unwrap(),
        LISTING_OPENS.get()
    );
    drop(idle);
    for trial in [
        Trial::Metadata,
        Trial::Page,
        Trial::Cold,
        Trial::Latency,
        Trial::Refresh(refresh),
    ] {
        compare_start(&root, target, small, trial);
    }
    after_writes(&mut files, &root, target, small);
    // A real refresh must account for changes made after the last snapshot.
    let extra = f.write(f.branch(1).join("changed.bin"), 16384);
    let mut outline = Builder::lab();
    let mut first = None;
    let mut resets = 0;
    ITEM_OPENS.set(0);
    let start = Instant::now();
    let (session, rows) = cold_with(
        &root,
        target,
        &UNINTERRUPTED,
        refresh,
        Some(&mut outline),
        &mut |_| {},
        |event| match event {
            None => {
                resets += 1;
                first = None;
                ITEM_OPENS.set(0);
            }
            Some((slot, row)) if first.is_none() => {
                first = Some(start.elapsed().as_micros());
                assert_eq!((slot, row.size), (1, Size::Complete(small + extra)));
                assert_eq!(ITEM_OPENS.get(), 0);
            }
            _ => {}
        },
    )
    .unwrap();
    let scan = start.elapsed().as_micros();
    assert_eq!(rows.map(|r| r.visited), [COUNT, 2, 0]);
    assert_eq!(
        rows.map(|r| r.size),
        [expected, small + extra, 0].map(Size::Complete)
    );
    let tree = outline.finish(rows).unwrap();
    assert_eq!(tree.folders()[0].files(), COUNT + 2);
    session.boundary().unwrap();
    drop(session);
    println!(
        "LAB_F5 new_bytes={} first_us={} scan_us={scan} resets={resets}",
        small + extra,
        first.unwrap()
    );
    // Place long names ahead of the existing short names in NTFS order.
    // Compare the same two branches, then drain the suspended page to EOF.
    for i in 0..64 {
        expected += f.write(
            f.branch(0).join(format!("item-!{i:02}{}", "я".repeat(60))),
            4096,
        );
    }
    compare_start(&root, target, small + extra, Trial::Long);
    let mut outline = Builder::lab();
    ITEM_OPENS.set(0);
    let (session, rows) = cold(&root, target, Some(&mut outline), |event| {
        if event.is_none() {
            ITEM_OPENS.set(0);
        }
    })
    .unwrap();
    assert_eq!(rows.map(|r| r.visited), [COUNT + 64, 2, 0]);
    assert_eq!(
        rows.map(|r| r.size),
        [expected, small + extra, 0].map(Size::Complete)
    );
    assert_eq!(ITEM_OPENS.get(), COUNT + 64);
    assert_eq!(
        outline.finish(rows).unwrap().folders()[0].files(),
        COUNT + 66
    );
    session.finish(()).unwrap();
    println!(
        "LAB_LONG_FULL files={} wide_bytes={expected} small_bytes={}",
        COUNT + 66,
        small + extra
    );
    // SAFETY: restore the test thread before cleanup.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END).unwrap() };
    let temp = files.dir.parent().unwrap().parent().unwrap().to_owned();
    drop(root);
    drop(files);
    drop(f);
    assert!(!temp.try_exists().unwrap());
    println!("LAB_FLAT cleanup=ok");
}

// The lifetime of a handle includes other work. Measure from return of
// the open to the start of close. Never add it to the elapsed scan time.
fn lifetimes(pass: &str, details: &[Detail], scan: Duration, cache_us: u128) {
    let pick = |label| details.iter().filter(move |e| e.0 == label);
    let mut opens = pick("open_metadata");
    let watched = opens.nth(1).unwrap();
    let final_open = opens.next().unwrap();
    let cache_open = opens.next().unwrap();
    assert!(opens.next().is_none());
    let mut batches = pick("close_batch");
    let final_close = batches.next().unwrap();
    let cache_close = batches.next().unwrap();
    assert!(batches.next().is_none());
    let listing = pick("listing").next().unwrap();
    let list_close = pick("close_listing").next().unwrap();
    let meta_close = pick("close_metadata").next().unwrap();
    let held = |a: &Detail, b: &Detail| (b.2 - b.1).checked_duration_since(a.2).unwrap();
    let meta = held(watched, meta_close);
    let cursor = held(listing, list_close);
    let confirm = held(final_open, final_close);
    let cache = held(cache_open, cache_close);
    assert!(cursor + list_close.1 <= meta);
    assert!(meta + meta_close.1 + confirm + final_close.1 <= scan);
    assert!((cache_open.1 + cache + cache_close.1).as_micros() <= cache_us);
    println!(
        "LAB_LIFETIME {pass} metadata_ns={} listing_ns={} listing_close_ns={} metadata_close_ns={} final_until_drop_ns={} final_drop_ns={} cache_until_drop_ns={} cache_drop_ns={}",
        meta.as_nanos(),
        cursor.as_nanos(),
        list_close.1.as_nanos(),
        meta_close.1.as_nanos(),
        confirm.as_nanos(),
        final_close.1.as_nanos(),
        cache.as_nanos(),
        cache_close.1.as_nanos()
    );
}

// Exercise all six orderings so each pause occupies every position twice.
// The root handle, counters and buffers are prepared before the burst.
// No allocation probe, console output or fixture stabilization sleep between
// the last writer close and the start of the immediate measurement.
fn after_writes(files: &mut Files, root: &Owned, target: Option<Volume>, small: u128) {
    const BURST: u32 = 128;
    const ORDERS: [[u64; 3]; 6] = [
        [0, 150, 2000],
        [150, 2000, 0],
        [2000, 0, 150],
        [2000, 150, 0],
        [150, 0, 2000],
        [0, 2000, 150],
    ];
    for (group, order) in ORDERS.iter().enumerate() {
        for (turn, &pause_ms) in order.iter().enumerate() {
            assert_eq!(files.created, COUNT);
            let stop = AtomicBool::new(false);
            let mut outline = Builder::lab();
            let mut ready = None;
            let mut retries = 0;
            TRACE.set(Some(Vec::with_capacity(42)));
            DETAILS.set(Some(Vec::with_capacity(64)));
            MEASURE.set(true);
            let writing = Instant::now();
            for n in COUNT..COUNT + BURST {
                let mut file = fs::File::create_new(files.path(n)).unwrap();
                files.created += 1;
                file.write_all(&[23; 4096]).unwrap();
            }
            let closed = Instant::now();
            if pause_ms != 0 {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
            let meter = profile::Run::begin();
            let start = meter.start;
            let result = cold_with(
                root,
                target,
                &stop,
                Schedule::default(),
                Some(&mut outline),
                &mut |_| panic!("unexpected batch before small folder"),
                |event| match event {
                    Some((1, row)) => {
                        let now = Instant::now();
                        assert_eq!((row.size, row.visited), (Size::Complete(small), 1));
                        assert!(ready.replace(now).is_none());
                        stop.store(true, Ordering::Release);
                    }
                    Some((2, row)) => assert_eq!(row.size, Size::Complete(0)),
                    Some(_) => panic!("wide folder finished first"),
                    None => {
                        assert!(ready.is_none());
                        retries += 1;
                    }
                },
            );
            assert_eq!(result.err(), Some("scan cancelled"));
            let report = meter.end(0, retries);
            let ready = ready.unwrap();
            let trace = TRACE.take().unwrap();
            let details = DETAILS.take().unwrap();
            let phase = |name| trace.iter().find(|e| e.0 == name).unwrap().1;
            let duration = |name| details.iter().find(|e| e.0 == name).unwrap().1.as_nanos();
            let setup = phase("roots") - start;
            let (page_bytes, page, first_node) = PAGE_TIME.take().unwrap();
            assert!((1..=3).contains(&first_node));
            assert_eq!(page_bytes, 4096);
            assert_eq!(ITEM_OPENS.get(), 0);
            assert!(setup <= ready - start);
            println!(
                "LAB_BURST group={} turn={} pause_ms={pause_ms} created={BURST} write_us={} gap_ns={} open_ns={} close_ns={} setup_ns={} first_node={first_node} page_ns={} throttle_ns={} small_ns={} total_ns={} retries={retries} wide_opens=0",
                group + 1,
                turn + 1,
                (closed - writing).as_micros(),
                (start - closed).as_nanos(),
                duration("open_metadata"),
                duration("close_before_watch"),
                setup.as_nanos(),
                page.as_nanos(),
                report.throttle().as_nanos(),
                (ready - start).as_nanos(),
                (ready - closed).as_nanos(),
            );
            // Delete only the suffix successfully created by this trial. The
            // existing Files guard owns it until removal has succeeded.
            while files.created > COUNT {
                fs::remove_file(files.path(files.created - 1)).unwrap();
                files.created -= 1;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Trial {
    Metadata,
    Page,
    Cold,
    Long,
    Latency,
    Refresh(Schedule),
}

// Same populated tree, alternating order. No application cache survives a
// trial. Stop both variants at the first small row, before any full scan.
fn compare_start(root: &Owned, target: Option<Volume>, small: u128, trial: Trial) {
    const PAIRS: usize = 40;
    let mut times = [[Duration::ZERO; PAIRS]; 2];
    let mut setup = times;
    let mut pages = times;
    let mut reads = [None; 2];
    for pair in 0..=PAIRS {
        for turn in 0..2 {
            let mode = (pair + turn) % 2;
            let stop = AtomicBool::new(false);
            let mut outline = Builder::lab();
            let mut elapsed = None;
            PINNED_OPENS.set([0, 0]);
            ITEM_OPENS.set(0);
            // Keep the watch, handle lifetimes and listing checks identical.
            // Change only one factor at a time.
            METADATA_READS.set(0);
            EXTRA_READS.set(matches!(trial, Trial::Metadata) && mode == 0);
            siblings::LEGACY.set(matches!(trial, Trial::Cold) && mode == 0);
            FULL_PAGE.set(matches!(trial, Trial::Page) && mode == 0);
            MEASURE.set(true);
            let start = Instant::now();
            let mut session = Session::start(root, target, &stop).unwrap();
            let initialized = start.elapsed();
            EXTRA_READS.set(false);
            let calls = METADATA_READS.get();
            let previous = reads[mode].replace(calls);
            assert!(previous.is_none_or(|n| n == calls));
            // Isolate paired comparisons from incidental delays. Inject
            // just the timing evidence, never sleeps or directory counts.
            session.first_turns = Schedule::ThreeWay;
            let plan = match (trial, mode) {
                // Identical stable order. Explicit refresh retains the
                // preceding count-only rule for a short first page.
                (Trial::Long, 0) => FIXED_ORDER,
                (Trial::Refresh(hint), 1) => hint,
                (Trial::Latency, 1) => {
                    let mut costs = [(Duration::ZERO, Duration::ZERO); 3];
                    costs[0] = (Duration::from_millis(108), Duration::from_millis(104));
                    session.first_turns = Schedule::after_discovery(costs);
                    Schedule::ThreeWay
                }
                _ => Schedule::default(),
            };
            LISTING_OPENS.set(0);
            let result = session.read_into(
                plan,
                |slot, row| {
                    elapsed = Some(start.elapsed());
                    assert_eq!((slot, row.size), (1, Size::Complete(small)));
                    stop.store(true, Ordering::Release);
                },
                Some(&mut outline),
                &mut |_| {},
            );
            let (bytes, read, _) = PAGE_TIME.take().unwrap();
            assert_eq!(bytes, if FULL_PAGE.take() { 16384 } else { 4096 });
            assert_eq!(result, Err("scan cancelled"));
            let reordered = mode == 1 && matches!(trial, Trial::Latency | Trial::Refresh(_));
            assert_eq!(LISTING_OPENS.get(), if reordered { 1 } else { 2 });
            assert!(session.confirmed.iter().all(Option::is_none));
            assert_eq!(PINNED_OPENS.get()[1], 2);
            let legacy = siblings::LEGACY.take() || matches!((trial, mode), (Trial::Long, 0));
            assert_eq!(ITEM_OPENS.get(), if legacy { 32 } else { 0 });
            if pair != 0 {
                setup[mode][pair - 1] = initialized;
                pages[mode][pair - 1] = read;
                times[mode][pair - 1] = elapsed.unwrap();
            }
        }
    }
    let [old, new] = reads.map(Option::unwrap);
    let (tag, variant) = match trial {
        Trial::Metadata => {
            assert_eq!(old - new, 7 * 3);
            println!("LAB_ANCHOR setup_metadata_before={old} after={new} opens=2");
            ("LAB_COMPARE", "single_read")
        }
        Trial::Page => {
            assert_eq!(old, new);
            ("LAB_PAGE", "compact")
        }
        Trial::Cold => {
            assert_eq!(old, new);
            ("LAB_COLD", "defer")
        }
        Trial::Long => {
            assert_eq!(old, new);
            for pair in 0..PAIRS {
                println!(
                    "LAB_LONG pair={} old_ns={} new_ns={} old_page_ns={} new_page_ns={} old_opens=32 new_opens=0",
                    pair + 1,
                    times[0][pair].as_nanos(),
                    times[1][pair].as_nanos(),
                    pages[0][pair].as_nanos(),
                    pages[1][pair].as_nanos()
                );
            }
            ("LAB_LONG", "space")
        }
        Trial::Latency => {
            assert_eq!(old, new);
            println!("LAB_PRIORITY simulated=true listings_before_cancel=2/1");
            ("LAB_PRIORITY", "simulated")
        }
        Trial::Refresh(_) => {
            assert_eq!(old, new);
            ("LAB_F5", "hint")
        }
    };
    for (stage, times) in [("setup", setup), ("listing", pages), ("small", times)] {
        // With a hint we list a different branch first.
        if stage == "listing" && matches!(trial, Trial::Refresh(_) | Trial::Latency) {
            continue;
        }
        let faster = times[1]
            .iter()
            .zip(&times[0])
            .filter(|(new, old)| new < old)
            .count();
        println!("{tag} stage={stage} {variant}_faster={faster} pairs={PAIRS}");
        for (mode, mut samples) in times.into_iter().enumerate() {
            samples.sort_unstable();
            let percentile = |p: usize| samples[(PAIRS * p).div_ceil(100) - 1].as_micros();
            println!(
                "{tag} stage={stage} {variant}={} pairs={PAIRS} p50_us={} p95_us={} max_us={}",
                mode == 1,
                percentile(50),
                percentile(95),
                percentile(100)
            );
        }
    }
}
