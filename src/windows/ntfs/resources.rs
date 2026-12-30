//! Test process only. Excludes parallel tests, directory setup and cleanup.
use super::super::load::cpu_ticks;
use super::*;
use windows::Win32::System::{ProcessStatus::*, Threading::*};

const CHILD: &str = "FOLDER_METER_RESOURCE_CHILD";

/// Keep unrelated test threads out of the process counters.
pub(super) fn isolated() -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    run_child("standard");
    if std::env::var("FOLDER_METER_LARGE_TEST").as_deref() == Ok("1")
        || (!cfg!(debug_assertions)
            && std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() == Ok("1"))
    {
        run_child("large");
    }
    false
}

pub(super) fn large_child() -> bool {
    std::env::var(CHILD).as_deref() == Ok("large")
}

fn run_child(mode: &str) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ntfs::tree::tests::native_resource_profile",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, mode)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    print!("{report}");
    assert!(
        output.status.success() && report.contains("LAB_RES done"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Clone, Copy)]
struct Usage {
    private: usize,
    working: usize,
    handles: u32,
}

fn sample() -> Usage {
    let len = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: len,
        ..Default::default()
    };
    let mut handles = 0;
    // SAFETY: pseudo-handle for this process. The extended structure starts
    // with PROCESS_MEMORY_COUNTERS and both sizes specify the full buffer.
    unsafe {
        let process = GetCurrentProcess();
        assert!(K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), len).as_bool());
        GetProcessHandleCount(process, &mut handles).unwrap();
    }
    Usage {
        private: memory.PrivateUsage,
        working: memory.WorkingSetSize,
        handles,
    }
}

pub(super) struct Meter {
    start: Instant,
    last: Instant,
    max_gap: Duration,
    cpu: u64,
    before: Usage,
    peak: Usage,
}

impl Meter {
    pub(super) fn start() -> Self {
        let before = sample();
        let cpu = cpu_ticks().unwrap();
        let start = Instant::now();
        Self {
            start,
            last: start,
            max_gap: Duration::ZERO,
            cpu,
            before,
            peak: before,
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    pub(super) fn observe(&mut self) {
        let now = sample();
        let tick = Instant::now();
        self.max_gap = self.max_gap.max(tick - self.last);
        self.last = tick;
        self.peak.private = self.peak.private.max(now.private);
        self.peak.working = self.peak.working.max(now.working);
        self.peak.handles = self.peak.handles.max(now.handles);
    }

    pub(super) fn finish(mut self, stage: &str, runs: u64) {
        self.observe();
        let ticks = cpu_ticks().unwrap() - self.cpu;
        let elapsed = self.elapsed();
        let end = sample();
        let base = self.before;
        let peak = self.peak;
        println!(
            "LAB_RES {stage} runs={runs} wall_us={} cpu_100ns={ticks} gap_us={}",
            elapsed.as_micros(),
            self.max_gap.as_micros()
        );
        println!(
            "LAB_RES {stage} private={}/{}/{} working={}/{}/{} handles={}/{}/{}",
            base.private,
            peak.private,
            end.private,
            base.working,
            peak.working,
            end.working,
            base.handles,
            peak.handles,
            end.handles
        );
        if stage == "scan" && elapsed >= Duration::from_secs(60) {
            // Include the end of the last iteration. No idle time is appended.
            assert!(
                ticks <= 450_000_000,
                "exceeded the one-minute scanner budget"
            );
        }
        assert!(end.handles <= base.handles + 2, "handle growth");
        assert!(
            end.private <= base.private + 4 * 1024 * 1024,
            "retained memory growth"
        );
    }
}
