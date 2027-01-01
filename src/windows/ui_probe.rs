//! Test binary only. No Shell, disk access, visible windows or external input.
use crate::{demo, helper::active_time};
use folder_meter::{
    binding::Check,
    lab::{
        LabLevel,
        responsiveness::{Monitor, Signal, Step},
    },
    progress::Change,
    scan::Schedule,
    snapshot::Outcome,
};
use std::{
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::Duration,
};
use windows::{
    Win32::{Foundation::*, System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::*},
    core::w,
};

const PROBE: u32 = WM_APP + 71;
static SIGNAL: Signal = Signal::new();
static RECEIVED: AtomicU32 = AtomicU32::new(0);

fn watch(ui: u32) {
    let mut monitor = Monitor::new(&SIGNAL);
    loop {
        match monitor.sample(active_time()) {
            Step::Post(n) => {
                // SAFETY: our own thread created its queue before starting us.
                // No pointers, handles, synchronous sends or UI locks.
                if unsafe { PostThreadMessageW(ui, PROBE, WPARAM(n as usize), LPARAM(0)) }.is_err()
                {
                    SIGNAL.stop();
                    return;
                }
                if n == 3 {
                    // Simulate a gap in both the monitor and the UI schedule.
                    thread::sleep(Duration::from_millis(3300));
                }
            }
            Step::Wait => (),
            Step::Stopped => return,
            Step::Unresponsive(age) => {
                // Only this test process, only after the four live checks.
                // Report timing via the exit code, independently of stdout.
                if RECEIVED.load(Ordering::Acquire) == 5 {
                    std::process::exit(35_000 + i32::try_from(age.as_millis()).unwrap());
                }
                std::process::exit(75);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn slow_scan(
    _: Schedule,
    _: &mut dyn FnMut(Change),
    _: &AtomicBool,
    _: &mut dyn FnMut(u32),
) -> Check<Outcome> {
    thread::sleep(Duration::from_secs(14));
    Err("UI probe exceeded test duration")
}

fn observe(msg: &MSG) -> bool {
    if !msg.hwnd.0.is_null() || msg.message != PROBE {
        return false;
    }
    let n = u32::try_from(msg.wParam.0).unwrap();
    assert_eq!(RECEIVED.swap(n, Ordering::AcqRel), n - 1);
    match n {
        1 => {
            // SAFETY: end only our own idle loop. The same thread will
            // then run the report loop with a deliberately slow worker.
            unsafe { PostQuitMessage(0) };
        }
        2 => (),
        3 => thread::sleep(Duration::from_millis(4000)),
        4 => thread::sleep(Duration::from_millis(450)),
        5 => {
            thread::sleep(Duration::from_secs(7));
            panic!("unresponsive UI not detected");
        }
        _ => panic!("unexpected UI probe"),
    }
    assert!(SIGNAL.acknowledge(n));
    true
}

pub(super) fn run() -> ! {
    // SAFETY: create a fresh, hidden control and queue on this thread.
    let (h, ui) = unsafe {
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("UI probe"),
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
        (h, GetCurrentThreadId())
    };
    thread::spawn(move || watch(ui));
    demo::pump(h, None, observe).unwrap();
    assert_eq!(RECEIVED.load(Ordering::Acquire), 1);
    demo::pump(h, Some((slow_scan, LabLevel::ROOT)), observe).unwrap();
    SIGNAL.stop();
    panic!("UI probe stopped unexpectedly")
}
