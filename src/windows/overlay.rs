//! A short experiment, in a disposable process. The UI thread never waits
//! for Shell or UIA after window creation. No retries after loss of trust.
use crate::{
    common::{self, Check},
    explorer, layer,
};
use folder_meter::{
    binding::{Bounds, MAX_AGE},
    overlay::{Frame, refresh_after, renew},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        System::LibraryLoader::GetModuleHandleW,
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
        | WM_SYSCOLORCHANGE | WM_QUERYENDSESSION | WM_ENDSESSION => {
            STALE.store(true, Ordering::Relaxed);
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    // SAFETY: unhandled messages retain standard Win32 semantics.
    unsafe { DefWindowProcW(h, msg, w, l) }
}

struct Layer(HWND);
impl Layer {
    fn new() -> Check<Self> {
        // SAFETY: called once on the message thread. This unowned popup
        // belongs only to our process. It starts hidden, without TOPMOST.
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
            CreateWindowExW(
                STYLES,
                class.lpszClassName,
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
            .map(Self)
            .map_err(|_| "layer")
        }
    }
}
impl Drop for Layer {
    fn drop(&mut self) {
        // SAFETY: same thread that created the private popup.
        unsafe {
            let _ = DestroyWindow(self.0);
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
    STALE.store(true, Ordering::Relaxed);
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
    let mut cloaked = 0u32;
    // SAFETY: read-only HWND queries into local buffers. No cross-process
    // synchronous SendMessage or input attachment.
    unsafe {
        let thread = GetWindowThreadProcessId(root, Some(&mut pid));
        if thread == 0
            || pid != frame.pid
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
            || ((frame.viewport.left..frame.viewport.right).contains(&cursor.x)
                && frame
                    .cells
                    .iter()
                    .any(|c| (c.top..c.bottom).contains(&cursor.y)))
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

fn pump() -> Check<()> {
    // SAFETY: dispatch queued messages on the window thread. Never keep
    // drawing through a backlog that could contain a pending invalidation.
    unsafe {
        let mut msg = MSG::default();
        for _ in 0..32 {
            let ready = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool();
            if STALE.load(Ordering::Relaxed) || (ready && msg.message == WM_QUIT) {
                return Err("view invalidated");
            }
            if !ready {
                return Ok(());
            }
            DispatchMessageW(&msg);
        }
    }
    Err("message backlog")
}

#[derive(Default)]
struct Timing {
    first_show: Option<Duration>,
    confirmed: usize,
    slowest: Duration,
}
pub fn run(light: bool) -> Check<()> {
    let mut timing = Timing::default();
    let result = trial(light, &mut timing);
    // Do not block on console output until after the layer has been destroyed.
    if let Some(first) = timing.first_show {
        println!(
            "LAB_OVERLAY first_show_us={} confirmations={} slowest_confirmation_us={}",
            first.as_micros(),
            timing.confirmed,
            timing.slowest.as_micros()
        );
    } else {
        println!("LAB_OVERLAY no_show");
    }
    result
}
fn trial(light: bool, timing: &mut Timing) -> Check<()> {
    common::ordinary_user()?;
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .map_err(|_| "DPI")?;
    normal_contrast()?;
    let clock = Instant::now();
    let (request, work) = mpsc::sync_channel::<()>(1);
    let (answer, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let mut reader = match explorer::Reader::new() {
                Ok(reader) => reader,
                Err(reason) => {
                    let _ = answer.send(Err(reason));
                    return;
                }
            };
            while work.recv().is_ok() {
                let reply = reader.capture(true);
                let failed = reply.is_err();
                if answer.send(reply).is_err() || failed {
                    break;
                }
            }
        })
        .map_err(|_| "capture worker")?;

    request.try_send(()).map_err(|_| "initial request")?;
    let frame = result
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| "initial capture timeout or failure")??;
    if clock.elapsed() >= MAX_AGE {
        return Err("initial capture expired");
    }
    let _system = Events::watch(frame.pid, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND)?;
    let _objects = Events::watch(frame.pid, EVENT_OBJECT_CREATE, EVENT_OBJECT_CONTENTSCROLLED)?;
    let window = Layer::new()?;
    let strip = layer::prepare(window.0, &frame, light)?;
    let mut interval = Duration::ZERO;
    let mut last = Duration::ZERO;
    let mut pending = None;
    let mut visible = false;
    loop {
        pump()?;
        let now = clock.elapsed();
        if now - last >= MAX_AGE {
            return Err("geometry expired");
        }
        if now >= Duration::from_secs(6) {
            return if visible {
                Ok(())
            } else {
                Err("trial expired")
            };
        }
        if pending.is_none() && (!visible || now - last >= interval) {
            request.try_send(()).map_err(|_| "request")?;
            pending = Some(now);
        }
        match result.try_recv() {
            Ok(reply) => {
                let start = pending.take().ok_or("unexpected reply")?;
                renew(&frame, &reply?, last, start, clock.elapsed())?;
                let elapsed = clock.elapsed() - start;
                timing.confirmed += 1;
                timing.slowest = timing.slowest.max(elapsed);
                interval = refresh_after(elapsed);
                last = start;
                normal_contrast()?;
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err("capture worker stopped"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if bounds(window.0)? != strip || unsafe { GetDpiForWindow(window.0) } != frame.dpi {
            return Err("popup moved");
        }
        unobstructed(&frame, window.0)?;
        pump()?;
        if clock.elapsed() - last >= MAX_AGE {
            return Err("geometry expired");
        }
        if !visible && pending.is_none() {
            // SAFETY: only our own hidden popup is shown. Never activate it.
            unsafe {
                SetWindowPos(
                    window.0,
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
            visible = true;
        }
        let wait = MAX_AGE
            .saturating_sub(clock.elapsed() - last)
            .as_millis()
            .min(25) as u32;
        if unsafe { MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return Err("message wait");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_layer_has_no_owner_input_or_topmost_and_is_destroyed() {
        let layer = Layer::new().unwrap();
        let h = layer.0;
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
                window: 1,
                pid: 1,
                born: 1,
                view: 2,
                rect: area,
                viewport: area,
                dpi: 96,
                cells: [10, 50, 90].map(|top| Bounds {
                    top,
                    bottom: top + 40,
                    ..area
                }),
            };
            assert_eq!(layer::prepare(h, &f, false).unwrap(), area);
            assert_eq!(bounds(h).unwrap(), area);
            assert!(!IsWindowVisible(h).as_bool());
            PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
            assert!(pump().is_err());
            assert!(STALE.load(Ordering::Relaxed));
            drop(layer);
            assert!(!IsWindow(Some(h)).as_bool());
        }
    }
}
