//! Test process only. Excludes parallel tests, directory setup and cleanup.
use super::*;
use windows::Win32::System::{ProcessStatus::*, Threading::*};

const CHILD: &str = "FOLDER_METER_RESOURCE_CHILD";

/// Keep unrelated test threads out of the process counters.
pub(super) fn isolated() -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ntfs::tree::tests::native_resource_profile",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    print!("{report}");
    assert!(
        output.status.success() && report.contains("LAB_RES done"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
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

fn cpu_ticks() -> u64 {
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: live process pseudo-handle, four separate FILETIME outputs.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut kernel,
            &mut user,
        )
        .unwrap();
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    ticks(kernel) + ticks(user)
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
        let cpu = cpu_ticks();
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
        let ticks = cpu_ticks() - self.cpu;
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
        assert!(end.handles <= base.handles + 2, "handle growth");
        assert!(
            end.private <= base.private + 4 * 1024 * 1024,
            "retained memory growth"
        );
    }
}
