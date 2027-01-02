//! A short experiment, in a disposable process. The UI thread never waits
//! for Shell or UIA after window creation. No retries after loss of trust.
use crate::{
    Trial,
    common::{self, Check},
    explorer, layer,
    shell::wake_event as reply_event,
};
use folder_meter::{
    binding::{Bounds, MAX_AGE},
    lab::LabLevel,
    overlay::{CLOSE_AFTER, Frame, next_wait, refresh_after, renew_layer},
};
use std::{
    os::windows::io::{AsRawHandle, OwnedHandle},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::{SetEvent, WaitForSingleObject},
        },
        UI::{Accessibility::*, HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

static STALE: AtomicBool = AtomicBool::new(false);
const STYLES: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0,
);

unsafe extern "system" fn procedure(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => return LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE | WM_DESTROY | WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_THEMECHANGED
        | WM_SYSCOLORCHANGE | WM_QUERYENDSESSION | WM_ENDSESSION | WM_POWERBROADCAST
        | WM_CANCELMODE => {
            STALE.store(true, Ordering::Release);
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: unhandled messages retain standard Win32 semantics.
    unsafe { DefWindowProcW(h, msg, w, l) }
}

#[derive(Clone, Copy)]
struct Closed {
    age: Duration,
    destroy: Duration,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    Show,
    FinishHidden,
}

struct Layer<'a> {
    hwnd: HWND,
    confirmed_start: Instant,
    closed: &'a mut Option<Closed>,
}
impl<'a> Layer<'a> {
    // Queue exactly one full confirmation before drawing. The original
    // geometry deadline applies throughout both operations. Do not fetch
    // a reply, renew the deadline or show anything in this method.
    fn prepare(
        &self,
        frame: &Frame,
        light: bool,
        request: &mpsc::SyncSender<Instant>,
    ) -> Check<(Bounds, Instant, Instant)> {
        pump(self.confirmed_start)?;
        let start = Instant::now();
        request
            .try_send(self.confirmed_start)
            .map_err(|_| "first confirmation")?;
        let strip = layer::prepare(self.hwnd, frame, light)?;
        let end = Instant::now();
        pump(self.confirmed_start)?;
        Ok((strip, start, end))
    }

    fn step(&self, mode: Trial, confirmed: usize, pending: bool, shown: bool) -> Check<Step> {
        match mode {
            Trial::CheckView => {
                // SAFETY: this thread owns the hidden popup for the entire trial.
                if shown || unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
                    return Err("unexpected visible layer");
                }
                if confirmed == TARGET && !pending {
                    return Ok(Step::FinishHidden);
                }
            }
            Trial::Show { .. } if !shown && !pending && confirmed > 0 => return Ok(Step::Show),
            Trial::Show { .. } => {}
        }
        Ok(Step::Wait)
    }

    fn validate(&self, strip: Bounds, frame: &Frame, process: &common::Owned) -> Check<()> {
        // SAFETY: this thread owns the layer throughout the check.
        if bounds(self.hwnd)? != strip || unsafe { GetDpiForWindow(self.hwnd) } != frame.dpi {
            return Err("popup moved");
        }
        unobstructed(frame, self.hwnd)?;
        pump(self.confirmed_start)?;
        process_alive(process)
    }

    fn register() -> Check<HINSTANCE> {
        // SAFETY: register once on the message thread in this process.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).map_err(|_| "module")?.0);
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: w!("FolderMeterLabLayer"),
                lpfnWndProc: Some(procedure),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err("class");
            }
            Ok(instance)
        }
    }

    fn new(
        instance: HINSTANCE,
        confirmed_start: Instant,
        closed: &'a mut Option<Closed>,
    ) -> Check<Self> {
        // SAFETY: private registered class on the same thread. This unowned
        // popup starts hidden, without TOPMOST.
        unsafe {
            CreateWindowExW(
                STYLES,
                w!("FolderMeterLabLayer"),
                w!("FolderMeter Lab"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )
            .map(|hwnd| Self {
                hwnd,
                confirmed_start,
                closed,
            })
            .map_err(|_| "layer")
        }
    }
}
impl Drop for Layer<'_> {
    fn drop(&mut self) {
        // SAFETY: same thread that created the private popup.
        unsafe {
            let start = Instant::now();
            if DestroyWindow(self.hwnd).is_ok() {
                let end = Instant::now();
                *self.closed = Some(Closed {
                    age: end.duration_since(self.confirmed_start),
                    destroy: end.duration_since(start),
                });
            }
        }
    }
}

unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    STALE.store(true, Ordering::Release);
}
struct Events(HWINEVENTHOOK);
impl Events {
    fn watch(pid: u32, first: u32, last: u32) -> Check<Self> {
        if pid == 0 {
            return Err("missing process");
        }
        // SAFETY: process-scoped out-of-context notifications. No DLL or
        // code in Explorer. Callback only invalidates this one-shot trial.
        let hook = unsafe {
            SetWinEventHook(
                first,
                last,
                None,
                Some(changed),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            return Err("notifications");
        }
        Ok(Self(hook))
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

fn bounds(h: HWND) -> Check<Bounds> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.map_err(|_| "window bounds")?;
    Ok(Bounds {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

fn normal_contrast() -> Check<()> {
    let mut high = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: SPI_GETHIGHCONTRAST writes this structure.
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            high.cbSize,
            Some((&raw mut high).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map_err(|_| "contrast")?;
    if high.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return Err("high contrast");
    }
    Ok(())
}

fn unobstructed(frame: &Frame, layer: HWND) -> Check<()> {
    let root = HWND(frame.window as *mut _);
    let view = HWND(frame.view as *mut _);
    let mut cursor = POINT::default();
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let mut pid = 0;
    let mut view_pid = 0;
    let mut cloaked = 0u32;
    // SAFETY: read-only HWND queries into local buffers. No cross-process
    // synchronous SendMessage or input attachment.
    unsafe {
        let thread = GetWindowThreadProcessId(root, Some(&mut pid));
        if thread == 0
            || pid != frame.pid
            || GetWindowThreadProcessId(view, Some(&mut view_pid)) == 0
            || view_pid != frame.pid
            || GetForegroundWindow() != root
            || !IsWindowVisible(root).as_bool()
            || IsIconic(root).as_bool()
            || !IsChild(root, view).as_bool()
            || !IsWindowVisible(view).as_bool()
            || GetDpiForWindow(root) != frame.dpi
            || bounds(root)? != frame.rect
            || bounds(view)? != frame.viewport
        {
            return Err("view moved or inactive");
        }
        DwmGetWindowAttribute(root, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4)
            .map_err(|_| "visibility")?;
        GetGUIThreadInfo(thread, &mut info).map_err(|_| "input state")?;
        GetCursorPos(&mut cursor).map_err(|_| "cursor")?;
        if cloaked != 0
            || info.hwndActive != root
            || info.flags.0 != 0
            || !info.hwndCapture.is_invalid()
            || !info.hwndCaret.is_invalid()
            || !info.hwndMenuOwner.is_invalid()
            || !info.hwndMoveSize.is_invalid()
            || frame.pointer_over_rows(cursor.x, cursor.y)
        {
            return Err("interaction or hidden window");
        }
        // Walk from the top until Explorer is found. Stop even on an
        // unrelated ambiguous overlap, an invalid handle or a cyclic list.
        let mut h = GetTopWindow(None).map_err(|_| "window order")?;
        for _ in 0..128 {
            if h == root {
                return Ok(());
            }
            if h != layer && IsWindowVisible(h).as_bool() {
                let r = bounds(h)?;
                if frame.cells.iter().any(|c| {
                    r.left < c.right && c.left < r.right && r.top < c.bottom && c.top < r.bottom
                }) {
                    return Err("other window over cells");
                }
            }
            h = GetWindow(h, GW_HWNDNEXT).map_err(|_| "lost window order")?;
        }
    }
    Err("window order budget")
}

#[cfg(test)]
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};

fn wait_for_activity(process: &common::Owned, ready: &OwnedHandle, wait: u32) -> Check<()> {
    // Put process exit first so it takes precedence over a simultaneous reply.
    let handles = [process.0, HANDLE(ready.as_raw_handle())];
    // SAFETY: both handles remain owned through this message-aware wait.
    match unsafe {
        MsgWaitForMultipleObjectsEx(Some(&handles), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    } {
        WAIT_OBJECT_0 => Err("Explorer process ended"),
        WAIT_FAILED => Err("message wait"),
        WAIT_TIMEOUT => Ok(()),
        state if state.0 == WAIT_OBJECT_0.0 + 1 || state.0 == WAIT_OBJECT_0.0 + 2 => Ok(()),
        _ => Err("unexpected wait state"),
    }
}

fn pump(confirmed: Instant) -> Check<()> {
    if STALE.load(Ordering::Acquire) {
        return Err("view invalidated");
    }
    // SAFETY: dispatch queued messages on the window thread. Never keep
    // drawing through a backlog that could contain a pending invalidation.
    unsafe {
        let mut msg = MSG::default();
        for _ in 0..32 {
            // PeekMessage can itself dispatch sent messages. Recheck before
            // dispatching a queued one, even when the backlog is short.
            if confirmed.elapsed() >= CLOSE_AFTER {
                return Err("geometry expired");
            }
            let ready = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool();
            if STALE.load(Ordering::Relaxed) || (ready && msg.message == WM_QUIT) {
                return Err("view invalidated");
            }
            if confirmed.elapsed() >= CLOSE_AFTER {
                return Err("geometry expired");
            }
            if !ready {
                return Ok(());
            }
            DispatchMessageW(&msg);
            if STALE.load(Ordering::Acquire) {
                return Err("view invalidated");
            }
        }
    }
    Err("message backlog")
}

const TARGET: usize = 10;

fn host_report() -> Check<String> {
    use windows::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::{
            SystemInformation::{
                IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_UNKNOWN, OSVERSIONINFOEXW,
            },
            SystemServices::{VER_NT_DOMAIN_CONTROLLER, VER_NT_SERVER, VER_NT_WORKSTATION},
            Threading::{GetCurrentProcess, IsWow64Process2},
        },
    };
    let mut info = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    let mut process = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
    // SAFETY: RtlGetVersion accepts the extended buffer identified by its size.
    // The pseudo-handle is borrowed. Both machine codes are stack outputs.
    unsafe {
        RtlGetVersion((&raw mut info).cast())
            .ok()
            .map_err(|_| "OS version")?;
        IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native))
            .map_err(|_| "native architecture")?;
    }
    let product = match u32::from(info.wProductType) {
        VER_NT_WORKSTATION => "workstation",
        VER_NT_SERVER => "server",
        VER_NT_DOMAIN_CONTROLLER => "domain-controller",
        _ => return Err("unidentified OS product"),
    };
    Ok(format!(
        "LAB_HOST utility={} nt={}.{}.{} product={product} native_x64={}",
        env!("CARGO_PKG_VERSION"),
        info.dwMajorVersion,
        info.dwMinorVersion,
        info.dwBuildNumber,
        native == IMAGE_FILE_MACHINE_AMD64 && process == IMAGE_FILE_MACHINE_UNKNOWN
    ))
}

fn capture_active(confirmed: Instant) -> Check<()> {
    if STALE.load(Ordering::Acquire) {
        return Err("view invalidated");
    }
    if confirmed.elapsed() >= CLOSE_AFTER {
        return Err("geometry expired");
    }
    Ok(())
}

struct Capture {
    frame: Check<Frame>,
    start: Instant,
    end: Instant,
}
impl Capture {
    fn overlap(&self, start: Instant, end: Instant) -> Duration {
        self.end
            .min(end)
            .saturating_duration_since(self.start.max(start))
    }
}

#[derive(Default)]
struct Timing {
    preparation: Duration,
    overlap: Duration,
    first_confirmed: Option<Duration>,
    initial: Option<(Duration, u32)>,
    first_show: Option<Duration>,
    confirmed: usize,
    slowest: Duration,
    closed: Option<Closed>,
}
impl Timing {
    fn check_result(&self) -> Check<()> {
        if self.first_show.is_some() {
            return Err("unexpected visible layer");
        }
        let closed = self.closed.ok_or("layer destruction unconfirmed")?;
        if closed.age >= MAX_AGE {
            return Err("layer closed past geometry deadline");
        }
        if self.initial.is_none() || self.confirmed != TARGET {
            return Err("view check incomplete");
        }
        Ok(())
    }
}

pub fn run(mode: Trial, level: LabLevel) -> Check<()> {
    let mut timing = Timing::default();
    let result = trial(mode, level, &mut timing);
    // Do not block on console output until after the layer has been destroyed.
    if let Some(first) = timing.first_confirmed {
        println!(
            "LAB_PREPARE prepare_us={} overlap_us={} first_confirmation_us={}",
            timing.preparation.as_micros(),
            timing.overlap.as_micros(),
            first.as_micros()
        );
    }
    if mode == Trial::CheckView {
        let result = result.and_then(|()| timing.check_result());
        let (initial, dpi) = timing.initial.unwrap_or_default();
        println!(
            "LAB_VIEW result={} depth={} dpi={} initial_us={} confirmations={} slowest_confirmation_us={} destroyed={} closed_age_us={} destroy_us={}",
            if result.is_ok() {
                "verified"
            } else {
                "stopped"
            },
            level.depth(),
            dpi,
            initial.as_micros(),
            timing.confirmed,
            timing.slowest.as_micros(),
            timing.closed.is_some(),
            timing.closed.map_or(0, |c| c.age.as_micros()),
            timing.closed.map_or(0, |c| c.destroy.as_micros()),
        );
        return result;
    }
    if let Some(first) = timing.first_show {
        let closed = timing.closed.ok_or("layer destruction unconfirmed")?;
        println!(
            "LAB_OVERLAY first_show_us={} confirmations={} slowest_confirmation_us={} depth={} closed_age_us={} destroy_us={}",
            first.as_micros(),
            timing.confirmed,
            timing.slowest.as_micros(),
            level.depth(),
            closed.age.as_micros(),
            closed.destroy.as_micros()
        );
        if closed.age >= MAX_AGE {
            return Err("layer closed past geometry deadline");
        }
    } else {
        println!("LAB_OVERLAY no_show depth={}", level.depth());
    }
    result
}
// The initial capture has the same deadline and invalidation rules as
// renewals. A queued answer must not win over an exit or a delivered event.
fn initial_frame(
    clock: Instant,
    process: &common::Owned,
    ready: &OwnedHandle,
    result: &mpsc::Receiver<Capture>,
) -> Check<Frame> {
    loop {
        pump(clock)?;
        match result.try_recv() {
            Ok(reply) => {
                pump(clock)?;
                process_alive(process)?;
                return reply.frame;
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err("capture worker stopped"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let wait = next_wait(clock.elapsed(), Duration::ZERO, None)?;
        if wait == 0 {
            return Err("initial capture expired");
        }
        wait_for_activity(process, ready, wait)?;
    }
}

fn process_alive(process: &common::Owned) -> Check<()> {
    // SAFETY: the retained process object is queried without blocking.
    if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
        return Err("Explorer process ended");
    }
    Ok(())
}

fn trial(mode: Trial, level: LabLevel, timing: &mut Timing) -> Check<()> {
    common::ordinary_user()?;
    if mode == Trial::CheckView {
        println!("{}", host_report()?);
    }
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .map_err(|_| "DPI")?;
    normal_contrast()?;
    let clock = Instant::now();
    let (identified, target) = mpsc::sync_channel(1);
    let (request, work) = mpsc::sync_channel::<Instant>(1);
    let (answer, result) = mpsc::sync_channel(1);
    let ready = reply_event()?;
    let wake = Arc::clone(&ready);
    std::thread::Builder::new()
        .spawn(move || {
            let (mut reader, pid, born) = match explorer::Reader::for_overlay(level) {
                Ok(ready) => ready,
                Err(reason) => {
                    let _ = identified.send(Err(reason));
                    return;
                }
            };
            if identified.send(Ok((pid, born))).is_err() {
                return;
            }
            // No Shell/UIA reads until the window thread has installed both hooks.
            while let Ok(confirmed) = work.recv() {
                let start = Instant::now();
                let frame = reader.capture(true, &|| capture_active(confirmed));
                let failed = frame.is_err();
                let reply = Capture {
                    frame,
                    start,
                    end: Instant::now(),
                };
                if answer.send(reply).is_err() {
                    break;
                }
                // SAFETY: this Arc keeps the event alive even after a timeout.
                if unsafe { SetEvent(HANDLE(wake.as_raw_handle())) }.is_err() {
                    STALE.store(true, Ordering::Release);
                    break;
                }
                if failed {
                    break;
                }
            }
        })
        .map_err(|_| "capture worker")?;

    let (pid, born) = target
        .recv_timeout(CLOSE_AFTER.saturating_sub(clock.elapsed()))
        .map_err(|_| "target timeout or failure")??;
    pump(clock)?;
    let process = explorer::pin_process(pid, born)?;
    let _system = Events::watch(pid, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND)?;
    let _objects = Events::watch(pid, EVENT_OBJECT_CREATE, EVENT_OBJECT_CONTENTSCROLLED)?;
    pump(clock)?;
    request.try_send(clock).map_err(|_| "initial request")?;
    let frame = initial_frame(clock, &process, &ready, &result)?;
    if (frame.pid, frame.born) != (pid, born) {
        return Err("initial process changed");
    }
    timing.initial = Some((clock.elapsed(), frame.dpi));
    let mut window = Layer::new(Layer::register()?, clock, &mut timing.closed)?;
    process_alive(&process)?;
    let (strip, preparing, prepared) = window.prepare(
        &frame,
        matches!(mode, Trial::Show { light: true }),
        &request,
    )?;
    timing.preparation = prepared - preparing;
    let mut interval = Duration::ZERO;
    let mut last = Duration::ZERO;
    let mut pending = Some(preparing - clock);
    loop {
        pump(window.confirmed_start)?;
        let now = clock.elapsed();
        if next_wait(now, last, None)? == 0 {
            break;
        }
        if pending.is_none() && now - last >= interval {
            request
                .try_send(window.confirmed_start)
                .map_err(|_| "request")?;
            pending = Some(now);
        }
        match result.try_recv() {
            Ok(reply) => {
                let start = pending.take().ok_or("unexpected reply")?;
                let delivered = clock.elapsed();
                if !renew_layer(&frame, &reply.frame?, last, start, delivered)? {
                    break;
                }
                if timing.confirmed == 0 {
                    timing.overlap = reply.overlap(preparing, prepared);
                    timing.first_confirmed = Some(delivered);
                }
                let elapsed = delivered - start;
                timing.confirmed += 1;
                timing.slowest = timing.slowest.max(elapsed);
                interval = refresh_after(elapsed);
                last = start;
                window.confirmed_start = clock + start;
                normal_contrast()?;
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err("capture worker stopped"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        window.validate(strip, &frame, &process)?;
        let step = window.step(
            mode,
            timing.confirmed,
            pending.is_some(),
            timing.first_show.is_some(),
        )?;
        if step != Step::Wait {
            if next_wait(clock.elapsed(), last, None)? == 0 {
                break;
            }
            if step == Step::FinishHidden {
                return Ok(());
            }
            // SAFETY: only our own hidden popup is shown. Never activate it.
            unsafe {
                SetWindowPos(
                    window.hwnd,
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                )
            }
            .map_err(|_| "show layer")?;
            timing.first_show = Some(clock.elapsed());
            // Showing may dispatch messages and change z-order. Recheck
            // immediately instead of waiting one tick with the popup visible.
            pump(window.confirmed_start)?;
            window.validate(strip, &frame, &process)?;
        }
        let wait = next_wait(clock.elapsed(), last, pending.is_none().then_some(interval))?;
        if wait == 0 {
            break;
        }
        wait_for_activity(&process, &ready, wait)?;
    }
    if timing.first_show.is_some() {
        Ok(())
    } else {
        Err("trial expired")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preparation_counts_only_shared_time() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        for (start, end, ms) in [
            (0, 10, 0),
            (0, 15, 5),
            (12, 18, 6),
            (15, 30, 5),
            (0, 30, 10),
            (20, 21, 0),
        ] {
            let reply = Capture {
                frame: Err("unused"),
                start: at(start),
                end: at(end),
            };
            assert_eq!(reply.overlap(at(10), at(20)), Duration::from_millis(ms));
        }
    }

    #[test]
    fn host_report_separates_product_from_build() {
        let report = host_report().unwrap();
        eprintln!("{report}");
        assert!(report.contains(" nt=10.0."));
        assert!(report.contains(" product="));
        assert!(report.contains(" native_x64="));
    }

    #[test]
    fn hidden_check_requires_all_confirmations_and_timely_destruction() {
        let mut t = Timing {
            initial: Some((Duration::from_millis(100), 96)),
            confirmed: TARGET,
            ..Timing::default()
        };
        assert_eq!(t.check_result(), Err("layer destruction unconfirmed"));
        t.closed = Some(Closed {
            age: MAX_AGE,
            destroy: Duration::ZERO,
        });
        assert_eq!(t.check_result(), Err("layer closed past geometry deadline"));
        t.closed.as_mut().unwrap().age = MAX_AGE - Duration::from_micros(1);
        assert_eq!(t.check_result(), Ok(()));
        for n in (0..TARGET).chain([TARGET + 1]) {
            t.confirmed = n;
            assert_eq!(t.check_result(), Err("view check incomplete"));
        }
        t.confirmed = TARGET;
        t.first_show = Some(Duration::ZERO);
        assert_eq!(t.check_result(), Err("unexpected visible layer"));
        t.first_show = None;
        t.initial = None;
        assert_eq!(t.check_result(), Err("view check incomplete"));
    }

    #[test]
    fn native_process_end_beats_simultaneous_reply_without_waiting() {
        let ready = reply_event().unwrap();
        let response = HANDLE(ready.as_raw_handle());
        // SAFETY: an unnamed test event models a signalled process handle.
        // No real process is started or terminated.
        unsafe {
            let process = common::Owned(CreateEventW(None, true, false, None).unwrap());
            SetEvent(response).unwrap();
            wait_for_activity(&process, &ready, 0).unwrap();
            assert_eq!(WaitForSingleObject(response, 0), WAIT_TIMEOUT);
            SetEvent(response).unwrap();
            SetEvent(process.0).unwrap();
            assert_eq!(
                wait_for_activity(&process, &ready, 0),
                Err("Explorer process ended")
            );
            assert_eq!(WaitForSingleObject(response, 0), WAIT_OBJECT_0);
        }
    }
    #[test]
    fn hidden_layer_has_no_owner_input_or_topmost_and_is_destroyed() {
        let mut closed = None;
        let instance = Layer::register().unwrap();
        let layer = Layer::new(instance, Instant::now(), &mut closed).unwrap();
        let h = layer.hwnd;
        // SAFETY: the test never shows the window or accesses Explorer.
        unsafe {
            let bits = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            assert_eq!(bits & STYLES.0, STYLES.0);
            assert_eq!(bits & WS_EX_TOPMOST.0, 0);
            assert!(GetWindow(h, GW_OWNER).is_err());
            assert!(!IsWindowVisible(h).as_bool());
            assert_eq!(
                procedure(h, WM_NCHITTEST, WPARAM(0), LPARAM(0)),
                LRESULT(HTTRANSPARENT as isize)
            );
            assert_eq!(
                procedure(h, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)),
                LRESULT(MA_NOACTIVATE as isize)
            );
            let area = Bounds {
                left: 10,
                top: 10,
                right: 310,
                bottom: 130,
            };
            let f = Frame {
                level: folder_meter::lab::LabLevel::ROOT,
                window: 1,
                pid: 1,
                born: 1,
                view: 2,
                rect: area,
                viewport: area,
                row_spans: [(10, 50), (50, 90), (90, 130)],
                dpi: 96,
                cells: [10, 50, 90].map(|top| Bounds {
                    top,
                    bottom: top + 40,
                    ..area
                }),
            };
            let (request, work) = mpsc::sync_channel(1);
            let (strip, start, end) = layer.prepare(&f, false, &request).unwrap();
            assert_eq!(strip, area);
            assert!(start <= end);
            assert_eq!(work.try_recv().unwrap(), layer.confirmed_start);
            assert!(work.try_recv().is_err());
            assert_eq!(
                layer.step(Trial::Show { light: false }, 0, true, false),
                Ok(Step::Wait)
            );
            // Force a failure in the rasterizer. The request must already
            // be queued, but no reply can enable a show on this path.
            let invalid = Frame { dpi: 0, ..f };
            assert_eq!(layer.prepare(&invalid, false, &request), Err("DPI"));
            assert_eq!(work.try_recv().unwrap(), layer.confirmed_start);
            assert!(work.try_recv().is_err());
            assert!(!IsWindowVisible(h).as_bool());
            // No fallback to a serial, unchecked draw if the worker has gone.
            drop(work);
            assert_eq!(
                layer.prepare(&f, false, &request),
                Err("first confirmation")
            );
            assert_eq!(
                capture_active(Instant::now() - CLOSE_AFTER),
                Err("geometry expired")
            );
            assert_eq!(bounds(h).unwrap(), area);
            assert!(!IsWindowVisible(h).as_bool());
            for n in 0..=TARGET {
                assert_eq!(layer.step(Trial::CheckView, n, true, false), Ok(Step::Wait));
                assert_eq!(
                    layer.step(Trial::CheckView, n, false, false),
                    Ok(if n == TARGET {
                        Step::FinishHidden
                    } else {
                        Step::Wait
                    })
                );
            }
            assert!(layer.step(Trial::CheckView, TARGET, false, true).is_err());
            for light in [false, true] {
                let mode = Trial::Show { light };
                assert_eq!(layer.step(mode, 0, false, false), Ok(Step::Wait));
                assert_eq!(layer.step(mode, 1, true, false), Ok(Step::Wait));
                assert_eq!(layer.step(mode, 1, false, false), Ok(Step::Show));
                assert_eq!(layer.step(mode, 2, false, true), Ok(Step::Wait));
            }
            assert!(!IsWindowVisible(h).as_bool());
            // Race a queued initial answer with a window message, an exited
            // process, and expiry. Never access or activate a foreign HWND.
            let (send, receive) = mpsc::sync_channel(1);
            let alive = common::Owned(CreateEventW(None, true, false, None).unwrap());
            let wake = reply_event().unwrap();
            let read = |start| initial_frame(start, &alive, &wake, &receive);
            let captured = || Capture {
                frame: Ok(f),
                start: Instant::now(),
                end: Instant::now(),
            };
            send.try_send(captured()).unwrap();
            PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
            assert_eq!(read(Instant::now()), Err("view invalidated"));
            assert!(STALE.swap(false, Ordering::AcqRel));
            assert_eq!(read(Instant::now() - CLOSE_AFTER), Err("geometry expired"));
            SetEvent(alive.0).unwrap();
            assert_eq!(read(Instant::now()), Err("Explorer process ended"));
            ResetEvent(alive.0).unwrap();
            send.try_send(captured()).unwrap();
            assert_eq!(read(Instant::now()), Ok(f));
            drop(send);
            assert_eq!(read(Instant::now()), Err("capture worker stopped"));
            println!(
                "LAB_INITIAL queued_close=blocked expired=blocked exit=blocked fresh=ok disconnected=blocked"
            );
            // A close already in the queue must prevent even the request.
            let (request, work) = mpsc::sync_channel(1);
            PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
            assert_eq!(layer.prepare(&f, false, &request), Err("view invalidated"));
            assert!(work.try_recv().is_err());
            assert_eq!(capture_active(Instant::now()), Err("view invalidated"));
            assert!(STALE.swap(false, Ordering::AcqRel));
            println!(
                "LAB_PREPARE_TEST requests_per_draw=1 invalid_dpi=blocked visible=false closed=blocked retired=blocked expired=blocked"
            );
            // Reuse the hidden test window for independent invalidations.
            // In production a trial ends permanently on the first signal.
            PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
            assert_eq!(pump(Instant::now()), Err("view invalidated"));
            assert!(STALE.swap(false, Ordering::AcqRel));
            for message in [WM_CANCELMODE, WM_POWERBROADCAST] {
                procedure(h, message, WPARAM(0), LPARAM(0));
                assert_eq!(pump(Instant::now()), Err("view invalidated"));
                assert!(STALE.swap(false, Ordering::AcqRel));
            }
            for event in [
                EVENT_OBJECT_CONTENTSCROLLED,
                EVENT_OBJECT_REORDER,
                EVENT_SYSTEM_FOREGROUND,
            ] {
                changed(HWINEVENTHOOK::default(), event, h, 0, 0, 0, 0);
                assert_eq!(pump(Instant::now()), Err("view invalidated"));
                assert!(STALE.swap(false, Ordering::AcqRel));
            }

            drop(layer);
            assert!(!IsWindow(Some(h)).as_bool());
            assert!(closed.is_some());
            assert!(STALE.swap(false, Ordering::AcqRel));

            // Only private hidden windows and test events. No foreign HWND
            // or Explorer thread is delayed. Alternate a missing answer with
            // a simulated 25 ms dispatch stall just before expiry.
            let process = common::Owned(CreateEventW(None, true, false, None).unwrap());
            let mut stalled = 0;
            for sample in 0..20 {
                let ready = reply_event().unwrap();
                let mut closed = None;
                let mut layer = Layer::new(instance, Instant::now(), &mut closed).unwrap();
                let h = layer.hwnd;
                assert!(!IsWindowVisible(h).as_bool());
                layer.confirmed_start = Instant::now();
                let mut wakes = 0;
                let mut delayed = false;
                loop {
                    let age = layer.confirmed_start.elapsed();
                    let stall_at = CLOSE_AFTER - Duration::from_millis(20);
                    if sample % 2 == 1 && !delayed && (stall_at..CLOSE_AFTER).contains(&age) {
                        // Model an answer queued while our own thread is late.
                        SetEvent(HANDLE(ready.as_raw_handle())).unwrap();
                        std::thread::sleep(Duration::from_millis(25));
                        delayed = true;
                    }
                    match pump(layer.confirmed_start) {
                        Err("geometry expired") => break,
                        Ok(()) => {}
                        other => panic!("unexpected pump state {other:?}"),
                    }
                    match next_wait(layer.confirmed_start.elapsed(), Duration::ZERO, None) {
                        Ok(wait) if wait > 0 => {
                            let wait = if sample % 2 == 1 && age < stall_at {
                                wait.min((stall_at - age).as_millis().max(1) as u32)
                            } else {
                                wait
                            };
                            wait_for_activity(&process, &ready, wait).unwrap();
                            wakes += 1;
                        }
                        Err("geometry expired") => break,
                        other => panic!("unexpected timer state {other:?}"),
                    }
                }
                drop(layer);
                if delayed {
                    // The late signal must not have been consumed as a renewal.
                    assert_eq!(
                        WaitForSingleObject(HANDLE(ready.as_raw_handle()), 0),
                        WAIT_OBJECT_0
                    );
                    stalled += 1;
                }
                assert!(!IsWindow(Some(h)).as_bool());
                assert!(STALE.swap(false, Ordering::AcqRel));
                let closed = closed.unwrap();
                println!(
                    "LAB_EXPIRY hidden=true signals=6 sample={sample} delayed={delayed} waits={wakes} closed_age_us={} destroy_us={}",
                    closed.age.as_micros(),
                    closed.destroy.as_micros()
                );
                assert!(closed.age >= CLOSE_AFTER - Duration::from_millis(1));
                assert!(closed.age < MAX_AGE);
            }
            assert!(stalled > 0, "no delayed reply was tested");
        }
    }
}
