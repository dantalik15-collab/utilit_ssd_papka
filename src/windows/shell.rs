//! One synchronous STA sample. No subscriptions, interface pointers or PIDLs
//! cross the apartment boundary. Only a single isolated Explorer view is allowed.
use crate::common::Check;
use folder_meter::{
    binding::{Bounds, NAMES, Shell},
    lab::LabLevel,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::ClientToScreen,
        Storage::EnhancedStorage::PKEY_Size,
        System::{Com::*, SystemServices::*, Variant::VARIANT},
        UI::{
            HiDpi::*,
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::Interface,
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

// Compare canonical COM identity only within one STA sample. A recycled
// HWND or the same path in a replacement view is not sufficient.
fn same_view(first: &impl Interface, last: &impl Interface) -> Check<()> {
    use windows::core::IUnknown;
    let a = first.cast::<IUnknown>().map_err(|_| "view identity")?;
    let b = last.cast::<IUnknown>().map_err(|_| "view identity")?;
    if a.as_raw() != b.as_raw() {
        return Err("active view replaced");
    }
    Ok(())
}

fn read(top: HWND, pid: u32, overlay: bool, level: LabLevel) -> Check<Shell> {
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
        same_view(&active, &latest)?;
        // The same view can navigate in place. Resolve the parent from the
        // just-queried active view, never via the earlier IFolderView.
        check_location()?;
        let current_view: IFolderView = latest.cast().map_err(|_| "recheck folder view")?;
        let current: IPersistFolder2 = current_view.GetFolder().map_err(|_| "recheck folder")?;
        let end = Pidl::new(current.GetCurFolder().map_err(|_| "recheck parent")?)?;
        if !level.parent_matches(&end.path()?) || GetForegroundWindow() != top {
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
// One OS thread per trial. Never keep an STA or its interfaces alive
// across a blocking channel wait. The MTA sends only one request at a time.
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
pub struct Worker {
    request: SyncSender<(isize, u32, bool)>,
    response: Receiver<Check<Shell>>,
}
impl Worker {
    pub fn new(level: LabLevel) -> Check<Self> {
        let (request, work) = sync_channel::<(isize, u32, bool)>(1);
        let (reply, response) = sync_channel(1);
        std::thread::Builder::new()
            .spawn(move || {
                while let Ok((hwnd, pid, overlay)) = work.recv() {
                    if reply.send(sample(hwnd, pid, overlay, level)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| "STA worker")?;
        Ok(Self { request, response })
    }
    pub fn sample(&self, hwnd: isize, pid: u32, overlay: bool) -> Check<Shell> {
        self.request
            .try_send((hwnd, pid, overlay))
            .map_err(|_| "STA unavailable")?;
        self.response
            .recv_timeout(folder_meter::binding::MAX_AGE)
            .map_err(|_| "STA timeout or failure")?
    }
}

fn sample(hwnd: isize, pid: u32, overlay: bool, level: LabLevel) -> Check<Shell> {
    // SAFETY: dedicated worker, balanced per-request initialization.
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
        let result = read(HWND(hwnd as *mut _), pid, overlay, level);
        CoUninitialize();
        result
    }
}

#[test]
fn native_view_check_rejects_replacement_in_same_apartment() {
    use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation2};
    // SAFETY: fresh STA. Use two local COM objects, no Explorer or desktop.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        {
            let api: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let first = api.CreateCacheRequest().unwrap();
            let alias = first.cast::<windows::core::IUnknown>().unwrap();
            let next = api.CreateCacheRequest().unwrap();
            assert_eq!(same_view(&first, &alias), Ok(()));
            assert_eq!(same_view(&first, &next), Err("active view replaced"));
        }
        CoUninitialize();
    }
}
