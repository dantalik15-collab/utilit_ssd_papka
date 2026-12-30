//! One shared budget survives short-lived workers and F5 refreshes.
//! No timer thread. Only the scanner consults it, at directory page boundaries.
use super::*;
use folder_meter::cpu::Budget;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

struct Meter {
    wall: Instant,
    ticks: u64,
    budget: Budget,
}

static METER: Mutex<Option<Meter>> = Mutex::new(None);

pub(super) fn delay() -> Check<Duration> {
    let mut slot = METER.lock().map_err(|_| "CPU accounting")?;
    let now = Instant::now();
    if slot
        .as_ref()
        .is_some_and(|m| now.duration_since(m.wall) < Duration::from_millis(20))
    {
        return Ok(Duration::ZERO);
    }
    let ticks = cpu_ticks()?;
    let Some(meter) = slot.as_mut() else {
        *slot = Some(Meter {
            wall: now,
            ticks,
            budget: Budget::default(),
        });
        return Ok(Duration::ZERO);
    };
    let elapsed = now.duration_since(meter.wall);
    let used = ticks.checked_sub(meter.ticks).ok_or("CPU clock")?;
    meter.wall = now;
    meter.ticks = ticks;
    Ok(meter
        .budget
        .charge(elapsed, Duration::from_micros(used / 10)))
}

pub(super) fn cpu_ticks() -> Check<u64> {
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: pseudo-handle for this process and four distinct output buffers.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut kernel,
            &mut user,
        )
        .map_err(|_| "process CPU time")?;
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok(ticks(kernel) + ticks(user))
}
