//! Test process only. Excludes parallel tests, directory setup and cleanup.
use super::super::load::cpu_ticks;
use super::*;
use std::sync::{Arc, Mutex, mpsc};
use windows::Win32::System::{ProcessStatus::*, Threading::*};

const CHILD: &str = "FOLDER_METER_RESOURCE_CHILD";

/// Keep unrelated test threads out of the process counters.
pub(super) fn isolated() -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    run_child("standard");
    let hosted = !cfg!(debug_assertions)
        && std::env::var("FOLDER_METER_CHECK_RUNNER_VOLUME").as_deref() == Ok("1");
    if hosted || std::env::var("FOLDER_METER_LARGE_TEST").as_deref() == Ok("1") {
        run_child("large");
    }
    if hosted || std::env::var("FOLDER_METER_FLAT_TEST").as_deref() == Ok("1") {
        run_child("flat");
    }
    false
}

pub(super) fn flat_child() -> bool {
    std::env::var(CHILD).as_deref() == Ok("flat")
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

struct Samples {
    last: Instant,
    max_gap: Duration,
    peak: Usage,
    count: u64,
}

impl Samples {
    fn record(&mut self) -> Usage {
        let now = sample();
        let tick = Instant::now();
        self.max_gap = self.max_gap.max(tick - self.last);
        self.last = tick;
        self.peak.private = self.peak.private.max(now.private);
        self.peak.working = self.peak.working.max(now.working);
        self.peak.handles = self.peak.handles.max(now.handles);
        self.count += 1;
        now
    }
}

pub(super) struct Meter {
    pub(super) start: Instant,
    cpu: u64,
    before: Usage,
    samples: Arc<Mutex<Samples>>,
    stop: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Meter {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

impl Meter {
    pub(super) fn start() -> Self {
        // Keep the sampler alive for both baseline and final measurements.
        // Take periodic readings even when the scanner is blocked on I/O.
        let (stop, rx) = mpsc::channel();
        let (ready, start_rx) = mpsc::sync_channel(0);
        let worker = std::thread::spawn(move || {
            let before = sample();
            let start = Instant::now();
            let samples = Arc::new(Mutex::new(Samples {
                last: start,
                max_gap: Duration::ZERO,
                peak: before,
                count: 1,
            }));
            if ready.send((start, before, Arc::clone(&samples))).is_err() {
                return;
            }
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(Duration::from_millis(20))
            {
                samples.lock().unwrap().record();
            }
        });
        let (start, before, samples) = start_rx.recv().unwrap();
        Self {
            start,
            cpu: cpu_ticks().unwrap(),
            before,
            samples,
            stop,
            worker: Some(worker),
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    pub(super) fn observe(&mut self) {
        self.samples.lock().unwrap().record();
    }

    pub(super) fn finish(self, stage: &str, runs: u64) {
        let mut samples = self.samples.lock().unwrap();
        let end = samples.record();
        let ticks = cpu_ticks().unwrap() - self.cpu;
        let elapsed = self.elapsed();
        let base = self.before;
        let peak = samples.peak;
        println!(
            "LAB_RES {stage} runs={runs} wall_us={} cpu_100ns={ticks} gap_us={} samples={}",
            elapsed.as_micros(),
            samples.max_gap.as_micros(),
            samples.count
        );
        drop(samples);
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
