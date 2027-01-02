//! Test-only timings on the flat fixture's scanner thread. No per-file
//! storage. Wall intervals are disjoint. Thread CPU overlaps those intervals.
use super::*;
use std::cell::RefCell;
use windows::Win32::System::Threading::GetThreadTimes;

#[derive(Default)]
struct Timing {
    count: u64,
    total: Duration,
    longest: Duration,
    slow: Duration,
    slow_count: u64,
}

impl Timing {
    fn add(&mut self, elapsed: Duration) {
        self.count += 1;
        self.total += elapsed;
        self.longest = self.longest.max(elapsed);
        if elapsed >= Duration::from_millis(1) {
            self.slow += elapsed;
            self.slow_count += 1;
        }
    }

    fn print(&self, pass: &str, phase: &str) {
        println!(
            "LAB_COST {pass} phase={phase} count={} total_us={} max_us={} slow_count={} slow_us={}",
            self.count,
            self.total.as_micros(),
            self.longest.as_micros(),
            self.slow_count,
            self.slow.as_micros()
        );
    }
}

#[derive(Default)]
struct Stats {
    page: Timing,
    open: Timing,
    verify: Timing,
    close: Timing,
    throttle: Timing,
    requested: Duration,
}

thread_local! {
    static ACTIVE: RefCell<Option<Stats>> = const { RefCell::new(None) };
}

pub(super) fn stamp() -> Option<Instant> {
    ACTIVE.with_borrow(Option::is_some).then(Instant::now)
}

pub(super) fn page(start: Option<Instant>) {
    if let Some(start) = start {
        ACTIVE.with_borrow_mut(|s| s.as_mut().unwrap().page.add(start.elapsed()));
    }
}

pub(super) fn pause(requested: Duration, elapsed: Duration) {
    ACTIVE.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.throttle.add(elapsed);
            s.requested += requested;
        }
    });
}

pub(super) fn file(start: Instant, opened: Instant, verified: Instant, closed: Instant) {
    ACTIVE.with_borrow_mut(|s| {
        let s = s.as_mut().unwrap();
        s.open.add(opened - start);
        s.verify.add(verified - opened);
        s.close.add(closed - verified);
    });
}

fn thread_ticks() -> [u64; 2] {
    let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
    // SAFETY: pseudo-handle for this thread and distinct writable outputs.
    unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut kernel,
            &mut user,
        )
        .unwrap();
    }
    [kernel, user].map(|v| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime))
}

pub(super) struct Run {
    pub start: Instant,
    ticks: [u64; 2],
}

impl Run {
    pub fn begin() -> Self {
        assert!(ACTIVE.replace(Some(Stats::default())).is_none());
        ITEM_OPENS.set(0);
        METADATA_READS.set(0);
        let ticks = thread_ticks();
        Self {
            start: Instant::now(),
            ticks,
        }
    }

    // Stop before cache checks, changes to the fixture and console output.
    pub fn end(self, files: u32, retries: usize) -> Report {
        let wall = self.start.elapsed();
        let [kernel, user] = thread_ticks();
        let s = ACTIVE.take().unwrap();
        let opens = ITEM_OPENS.get();
        if retries == 0 {
            assert_eq!(opens, files);
            assert_eq!(s.open.count, u64::from(files) + 1);
        }
        Report {
            wall,
            stats: s,
            opens,
            metadata: METADATA_READS.get(),
            retries,
            kernel: kernel - self.ticks[0],
            user: user - self.ticks[1],
        }
    }
}

pub(super) struct Report {
    pub wall: Duration,
    stats: Stats,
    opens: u32,
    metadata: u64,
    retries: usize,
    kernel: u64,
    user: u64,
}

impl Report {
    pub fn throttle(&self) -> Duration {
        self.stats.throttle.total
    }

    pub fn print(&self, pass: &str) {
        let s = &self.stats;
        let mut other = self.wall;
        for (phase, timing) in [
            ("listing", &s.page),
            ("open", &s.open),
            ("verify", &s.verify),
            ("close", &s.close),
            ("throttle", &s.throttle),
        ] {
            other = other
                .checked_sub(timing.total)
                .expect("overlapping scan timings");
            timing.print(pass, phase);
        }
        println!(
            "LAB_SCAN {pass} wall_us={} kernel_100ns={} user_100ns={} requested_us={} other_us={} wide_opens={} metadata={} retries={}",
            self.wall.as_micros(),
            self.kernel,
            self.user,
            s.requested.as_micros(),
            other.as_micros(),
            self.opens,
            self.metadata,
            self.retries
        );
    }
}

#[test]
fn native_scan_meter_is_thread_local_and_resets() {
    assert!(stamp().is_none());
    let _run = Run::begin();
    assert!(stamp().is_some());
    std::thread::spawn(|| assert!(stamp().is_none()))
        .join()
        .unwrap();
    let mut t = Timing::default();
    for us in [999, 1000, 1001] {
        t.add(Duration::from_micros(us));
    }
    assert_eq!((t.count, t.slow_count), (3, 2));
    assert_eq!(
        (
            t.total.as_micros(),
            t.slow.as_micros(),
            t.longest.as_micros()
        ),
        (3000, 2001, 1001)
    );
    pause(Duration::from_millis(3), Duration::from_millis(7));
    let s = ACTIVE.take().unwrap();
    assert_eq!(s.requested.as_millis(), 3);
    assert_eq!(s.throttle.total.as_millis(), 7);
    assert_eq!(s.open.count, 0);
    let run = Run::begin();
    let report = run.end(0, 1);
    assert_eq!(report.stats.throttle.count, 0);
    assert_eq!(report.stats.requested, Duration::ZERO);
    assert!(stamp().is_none());
}
