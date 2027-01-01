//! One message-pumping STA per trial. No subscriptions, interface pointers or PIDLs
//! cross the apartment boundary. Only a single isolated Explorer view is allowed.
use crate::common::Check;
use folder_meter::{
    binding::{Bounds, MAX_AGE, NAMES, Shell},
    lab::LabLevel,
};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        Storage::EnhancedStorage::PKEY_Size,
        System::{
            Com::*,
            SystemServices::*,
            Threading::{CreateEventW, SetEvent},
            Variant::VARIANT,
        },
        UI::{
            HiDpi::*,
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::{IUnknown, Interface},
};

struct Pidl(*mut ITEMIDLIST);
impl Pidl {
    fn new(raw: *mut ITEMIDLIST) -> Check<Self> {
        if raw.is_null() {
            return Err("empty PIDL");
        }
        Ok(Self(raw))
    }
    fn path(&self) -> Check<String> {
        let mut buf = [0u16; 512];
        // SAFETY: self owns an absolute PIDL from Shell, buf is writable.
        if !unsafe { SHGetPathFromIDListEx(self.0, &mut buf, GPFIDL_DEFAULT) }.as_bool() {
            return Err("non-filesystem PIDL");
        }
        let end = buf
            .iter()
            .position(|&x| x == 0)
            .ok_or("truncated PIDL path")?;
        String::from_utf16(&buf[..end]).map_err(|_| "PIDL path encoding")
    }
}
impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: PIDLs returned by Item, GetCurFolder and ILCombine use the task allocator.
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

// Keep the canonical IUnknown alive across BOTH Shell reads, the UIA
// snapshots between them, and all renewals. Never compare released pointers.
#[derive(Default)]
struct View(Option<IUnknown>);
impl View {
    fn check(&mut self, current: &impl Interface) -> Check<()> {
        let identity = current.cast::<IUnknown>().map_err(|_| "view identity")?;
        match &self.0 {
            Some(original) if original.as_raw() != identity.as_raw() => {
                return Err("active view replaced");
            }
            Some(_) => (),
            None => self.0 = Some(identity),
        }
        Ok(())
    }
}

fn read(top: HWND, pid: u32, overlay: bool, level: LabLevel, pinned: &mut View) -> Check<Shell> {
    // SAFETY: STA initialized by the caller. All COM objects are local and
    // dropped before CoUninitialize. No strings from UIA are used as paths.
    unsafe {
        let windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).map_err(|_| "ShellWindows")?;
        if windows.Count().map_err(|_| "window count")? != 1 {
            return Err("lab requires one Shell window and one tab");
        }
        let dispatch = windows
            .Item(&VARIANT::from(0i32))
            .map_err(|_| "Shell window")?;
        let browser: IWebBrowserApp = dispatch.cast().map_err(|_| "browser interface")?;
        if browser.HWND().map_err(|_| "browser HWND")?.0 != top.0 as isize
            || GetForegroundWindow() != top
        {
            return Err("Shell/foreground mismatch");
        }
        let check_location = || {
            let url = browser.LocationURL().map_err(|_| "location")?;
            if !level.url_matches(&url) {
                return Err("unexpected lab location");
            }
            Ok(())
        };
        check_location()?;
        let services: IServiceProvider = dispatch.cast().map_err(|_| "Shell services")?;
        let host: IShellBrowser = services
            .QueryService(&SID_STopLevelBrowser)
            .map_err(|_| "Shell browser")?;
        let active = host.QueryActiveShellView().map_err(|_| "active view")?;
        pinned.check(&active)?;
        let child = active.GetWindow().map_err(|_| "view HWND")?;
        let mut owner = 0;
        if !IsChild(top, child).as_bool()
            || !IsWindowVisible(child).as_bool()
            || GetWindowThreadProcessId(child, Some(&mut owner)) == 0
            || owner != pid
        {
            return Err("not a visible Explorer child");
        }
        let mut rect = RECT::default();
        GetWindowRect(child, &mut rect).map_err(|_| "view rectangle")?;
        let bounds = Bounds {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let view: IFolderView = active.cast().map_err(|_| "folder view")?;
        if view.GetCurrentViewMode().map_err(|_| "view mode")? != FVM_DETAILS.0 as u32
            || view.ItemCount(SVGIO_ALLVIEW).map_err(|_| "row count")? != NAMES.len() as i32
        {
            return Err("expected Details with three visible folders");
        }
        if overlay && view.ItemCount(SVGIO_SELECTION).map_err(|_| "selection")? != 0 {
            return Err("clear selection");
        }
        let folder: IPersistFolder2 = view.GetFolder().map_err(|_| "folder identity")?;
        let parent = Pidl::new(folder.GetCurFolder().map_err(|_| "current folder")?)?;
        if !level.parent_matches(&parent.path()?) {
            return Err("wrong parent PIDL");
        }
        let columns: IColumnManager = active.cast().map_err(|_| "column manager")?;
        let n = columns
            .GetColumnCount(CM_ENUM_VISIBLE)
            .map_err(|_| "visible columns")? as usize;
        if !(2..=32).contains(&n) {
            return Err("column budget");
        }
        let mut storage = [PROPERTYKEY::default(); 32];
        let keys = &mut storage[..n];
        columns
            .GetColumns(CM_ENUM_VISIBLE, keys)
            .map_err(|_| "property keys")?;
        let mut sizes = keys
            .iter()
            .enumerate()
            .filter(|(_, key)| **key == PKEY_Size);
        let (size_column, _) = sizes.next().ok_or("System.Size not visible")?;
        if sizes.next().is_some() {
            return Err("multiple System.Size columns");
        }
        let items: IShellFolder = view.GetFolder().map_err(|_| "Shell folder")?;
        let mut origins = [(0, 0); 3];
        let mut seen = [false; 3];
        for i in 0..3 {
            let item = Pidl::new(view.Item(i).map_err(|_| "child PIDL")?)?;
            let absolute = Pidl::new(ILCombine(Some(parent.0), Some(item.0)))?;
            let slot = level.child_slot(&absolute.path()?)?;
            if seen[slot] {
                return Err("duplicate child PIDL");
            }
            seen[slot] = true;
            let expected = SFGAO_FILESYSTEM.0 | SFGAO_FOLDER.0;
            let mut mask = expected | SFGAO_LINK.0 | SFGAO_STREAM.0;
            items
                .GetAttributesOf(&[item.0], &mut mask)
                .map_err(|_| "folder attributes")?;
            if mask != expected {
                return Err("not a plain Shell folder");
            }
            let mut point = view
                .GetItemPosition(item.0)
                .map_err(|_| "Shell item position unavailable")?;
            if !ClientToScreen(child, &mut point).as_bool() {
                return Err("screen position");
            }
            origins[slot] = (point.x, point.y);
        }
        let latest = host.QueryActiveShellView().map_err(|_| "recheck view")?;
        if GetForegroundWindow() != top || latest.GetWindow().map_err(|_| "recheck view")? != child
        {
            return Err("view changed");
        }
        pinned.check(&latest)?;
        // The same view can navigate in place. Resolve the parent from the
        // just-queried active view, never via the earlier IFolderView.
        check_location()?;
        let current_view: IFolderView = latest.cast().map_err(|_| "recheck folder view")?;
        let current: IPersistFolder2 = current_view.GetFolder().map_err(|_| "recheck folder")?;
        let end = Pidl::new(current.GetCurFolder().map_err(|_| "recheck parent")?)?;
        if !level.parent_matches(&end.path()?)
            || browser.HWND().map_err(|_| "browser HWND")?.0 != top.0 as isize
            || windows.Count().map_err(|_| "window count")? != 1
            || GetForegroundWindow() != top
        {
            return Err("lab parent changed");
        }
        Ok(Shell {
            level,
            view: child.0 as isize,
            bounds,
            columns: n,
            size_column,
            origins,
        })
    }
}

// These are two distinct unnamed events, one per consumer. Only one
// request can be outstanding, so auto-reset does not lose a wakeup.
pub(super) fn wake_event() -> Check<Arc<OwnedHandle>> {
    // SAFETY: transfer ownership of a newly created non-inheritable event once.
    unsafe {
        let event = CreateEventW(None, false, false, None).map_err(|_| "wake event")?;
        Ok(Arc::new(OwnedHandle::from_raw_handle(event.0)))
    }
}

struct Apartment;
impl Apartment {
    fn enter() -> Check<Self> {
        // SAFETY: this dedicated thread has no previous COM initialization.
        unsafe {
            if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .0
                .is_null()
            {
                return Err("STA DPI");
            }
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|_| "STA initialization")?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the guard and all its COM clients stay in the same scope on this STA.
        unsafe { CoUninitialize() }
    }
}

fn pump() -> Check<()> {
    // SAFETY: only this thread's queue is drained. Do not accept a sample
    // through an unresolved backlog or after a shutdown request.
    unsafe {
        let mut msg = MSG::default();
        for _ in 0..32 {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                return Ok(());
            }
            if msg.message == WM_QUIT {
                return Err("STA quit");
            }
            if !msg.hwnd.is_invalid() {
                DispatchMessageW(&msg);
            }
        }
    }
    Err("STA message backlog")
}

struct Request {
    hwnd: isize,
    pid: u32,
    overlay: bool,
    started: Instant,
}
impl Request {
    fn remaining(started: Instant) -> Check<std::time::Duration> {
        let time = MAX_AGE.saturating_sub(started.elapsed());
        if time.is_zero() {
            Err("geometry expired")
        } else {
            Ok(time)
        }
    }
}

fn serve(
    work: Receiver<Request>,
    wake: &OwnedHandle,
    reply: &SyncSender<Check<Shell>>,
    mut sample: impl FnMut(&mut View, Request) -> Check<Shell>,
) -> Check<()> {
    let _sta = Apartment::enter()?;
    // Reverse drop order releases the identity before CoUninitialize.
    let mut pinned = View::default();
    let handles = [HANDLE(wake.as_raw_handle())];
    loop {
        // SAFETY: wake remains owned for the entire call. Windows can
        // deliver COM messages while the MTA is collecting UIA properties.
        let state = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), 1000, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        pump()?;
        if state.0 == WAIT_OBJECT_0.0 + 1 {
            continue;
        }
        if state == WAIT_TIMEOUT {
            return Err("STA idle timeout");
        }
        if state != WAIT_OBJECT_0 {
            return Err("STA wait");
        }
        let Ok(request) = work.try_recv() else {
            return Ok(());
        };
        let started = request.started;
        Request::remaining(started)?;
        let result = sample(&mut pinned, request)?;
        pump()?;
        Request::remaining(started)?;
        if reply.try_send(Ok(result)).is_err() {
            return Ok(());
        }
    }
}

// One caller, one bounded request, no retries after any failure. A timed-out
// worker may still be inside COM. Never join it or reuse its response channel.
pub struct Worker {
    request: Option<SyncSender<Request>>,
    response: Receiver<Check<Shell>>,
    wake: Arc<OwnedHandle>,
}
impl Worker {
    pub fn new(level: LabLevel) -> Check<Self> {
        Self::spawn(move |view, r| read(HWND(r.hwnd as *mut _), r.pid, r.overlay, level, view))
    }
    fn spawn(
        sample: impl FnMut(&mut View, Request) -> Check<Shell> + Send + 'static,
    ) -> Check<Self> {
        let (request, work) = sync_channel(1);
        let (reply, response) = sync_channel(1);
        let wake = wake_event()?;
        let event = Arc::clone(&wake);
        std::thread::Builder::new()
            .spawn(move || {
                if let Err(reason) = serve(work, &event, &reply, sample) {
                    let _ = reply.try_send(Err(reason));
                }
            })
            .map_err(|_| "STA worker")?;
        Ok(Self {
            request: Some(request),
            response,
            wake,
        })
    }
    fn signal(&self) -> Check<()> {
        // SAFETY: self retains a reference to the event even after a timeout.
        unsafe { SetEvent(HANDLE(self.wake.as_raw_handle())) }.map_err(|_| "STA signal")
    }
    fn close(&mut self) {
        if self.request.take().is_some() {
            let _ = self.signal();
        }
    }
    pub fn sample(
        &mut self,
        hwnd: isize,
        pid: u32,
        overlay: bool,
        started: Instant,
    ) -> Check<Shell> {
        let result = self.exchange(Request {
            hwnd,
            pid,
            overlay,
            started,
        });
        if result.is_err() {
            self.close();
        }
        result
    }
    fn exchange(&self, request: Request) -> Check<Shell> {
        let tx = self.request.as_ref().ok_or("STA retired")?;
        let started = request.started;
        Request::remaining(started)?;
        tx.try_send(request).map_err(|_| "STA unavailable")?;
        self.signal()?;
        let result = self
            .response
            .recv_timeout(Request::remaining(started)?)
            .map_err(|_| "STA timeout or failure")??;
        Request::remaining(started)?;
        Ok(result)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc::RecvTimeoutError, time::Duration};

    // An independent COM object per simulated view. Keep UI Automation
    // out of the STA just as in production. No files or windows are used.
    fn local_object() -> IUnknown {
        // SAFETY: null input creates a new, empty stream owned by this STA.
        unsafe { SHCreateMemStream(None) }
            .expect("test stream")
            .cast()
            .unwrap()
    }

    fn same_layout() -> Shell {
        Shell {
            level: LabLevel::ROOT,
            view: 7,
            bounds: Bounds::default(),
            columns: 2,
            size_column: 1,
            origins: [(0, 0); 3],
        }
    }

    fn capture(worker: &mut Worker) -> Check<Shell> {
        worker.sample(7, 42, true, Instant::now())
    }

    #[test]
    fn native_view_check_rejects_replacement_in_same_apartment() {
        let _sta = Apartment::enter().unwrap();
        let mut pinned = View::default();
        let first = local_object();
        let alias = first.cast::<IStream>().unwrap();
        let next = local_object();
        pinned.check(&first).unwrap();
        pinned.check(&alias).unwrap();
        assert_eq!(pinned.check(&next), Err("active view replaced"));
    }

    #[test]
    fn native_replacement_between_shell_reads_retires_the_trial() {
        for replace_at in [2, 3, 4] {
            let mut index = 0;
            let mut w = Worker::spawn(move |view, _| {
                index += 1;
                let identity = if index == 1 || index == replace_at {
                    local_object()
                } else {
                    view.0.as_ref().unwrap().clone()
                };
                view.check(&identity)?;
                Ok(same_layout())
            })
            .unwrap();
            for _ in 1..replace_at {
                assert_eq!(capture(&mut w), Ok(same_layout()));
            }
            assert_eq!(capture(&mut w), Err("active view replaced"));
            assert_eq!(capture(&mut w), Err("STA retired"));
        }
        println!("LAB_STA replacement_at=2,3,4 retries=0");
    }

    #[test]
    fn native_sta_retires_on_provider_error() {
        let mut w = Worker::spawn(|view, _| {
            if view.0.is_some() {
                return Err("provider read failed");
            }
            view.check(&local_object())?;
            Ok(same_layout())
        })
        .unwrap();
        assert_eq!(capture(&mut w), Ok(same_layout()));
        assert_eq!(capture(&mut w), Err("provider read failed"));
        assert_eq!(capture(&mut w), Err("STA retired"));
        println!("LAB_STA provider_error=blocked");
    }

    #[test]
    fn native_sta_closes_on_quit_or_backlog_before_reply() {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        for quit in [true, false] {
            let mut w = Worker::spawn(move |_, _| {
                // SAFETY: post only to this test STA's own queue.
                unsafe {
                    if quit {
                        PostQuitMessage(0);
                    } else {
                        for _ in 0..32 {
                            PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0))
                                .unwrap();
                        }
                    }
                }
                Ok(same_layout())
            })
            .unwrap();
            assert_eq!(
                capture(&mut w),
                Err(if quit {
                    "STA quit"
                } else {
                    "STA message backlog"
                })
            );
            assert_eq!(capture(&mut w), Err("STA retired"));
        }
        println!("LAB_STA quit=blocked backlog=blocked");
    }

    #[test]
    fn native_sta_timeout_and_expired_capture_never_reuse_a_reply() {
        let mut expired = Worker::spawn(|_, _| panic!("expired request sent")).unwrap();
        assert_eq!(
            expired.sample(7, 42, true, Instant::now() - MAX_AGE),
            Err("geometry expired")
        );
        assert_eq!(capture(&mut expired), Err("STA retired"));

        let (resume, wait) = sync_channel(1);
        let mut first = true;
        let mut w = Worker::spawn(move |_, _| {
            if !std::mem::take(&mut first) {
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            Ok(same_layout())
        })
        .unwrap();
        assert_eq!(capture(&mut w), Ok(same_layout()));
        let started = Instant::now();
        assert!(matches!(
            w.sample(7, 42, true, started),
            Err("STA timeout or failure" | "geometry expired")
        ));
        // Make the delayed reply unambiguously late even with timer rounding.
        std::thread::sleep(MAX_AGE.saturating_sub(started.elapsed()) + Duration::from_millis(1));
        resume.send(()).unwrap();
        assert_eq!(
            w.response.recv_timeout(Duration::from_secs(2)).unwrap(),
            Err("geometry expired")
        );
        assert_eq!(capture(&mut w), Err("STA retired"));
        println!("LAB_STA expired=blocked late_reply=discarded");
    }

    #[test]
    fn native_sta_keeps_one_identity_and_wakes_on_close() {
        let mut w = Worker::spawn(|view, _| {
            let identity = view.0.clone().unwrap_or_else(local_object);
            view.check(&identity)?;
            Ok(same_layout())
        })
        .unwrap();
        for _ in 0..64 {
            assert_eq!(capture(&mut w), Ok(same_layout()));
        }
        w.close();
        assert_eq!(
            w.response.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );
        assert_eq!(capture(&mut w), Err("STA retired"));
        println!("LAB_STA unchanged=64 shutdown=disconnected");
    }
}
