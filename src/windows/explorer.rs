use crate::{
    common::{Check, Owned},
    shell, volume,
};
pub use folder_meter::binding::NAMES;
use folder_meter::binding::{self, Bounds, Header, Layout, Row};
use std::time::Instant;
use windows::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{
            Com::*,
            SystemInformation::GetWindowsDirectoryW,
            Threading::*,
            Variant::{VARIANT, VT_BSTR},
        },
        UI::{Accessibility::*, HiDpi::*, WindowsAndMessaging::*},
    },
    core::PWSTR,
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed on this thread after successful initialization.
        unsafe { CoUninitialize() }
    }
}
fn logon(process: HANDLE) -> Check<(LUID, u32)> {
    // SAFETY: two fixed-size token queries into matching output structures.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).map_err(|_| "process token")?;
        let token = Owned(token);
        let mut stats = TOKEN_STATISTICS::default();
        let mut len = 0;
        GetTokenInformation(
            token.0,
            TokenStatistics,
            Some((&raw mut stats).cast()),
            size_of_val(&stats) as u32,
            &mut len,
        )
        .map_err(|_| "token statistics")?;
        if len as usize != size_of_val(&stats) {
            return Err("invalid token statistics");
        }
        let mut session = 0u32;
        GetTokenInformation(
            token.0,
            TokenSessionId,
            Some((&raw mut session).cast()),
            4,
            &mut len,
        )
        .map_err(|_| "token session")?;
        if len != 4 {
            return Err("invalid token session");
        }
        Ok((stats.AuthenticationId, session))
    }
}
#[derive(Clone, Copy, PartialEq)]
struct Target {
    window: HWND,
    pid: u32,
    rect: RECT,
    born: FILETIME,
}
fn foreground() -> Check<(Target, Owned)> {
    // SAFETY: synchronous window queries into local buffers. Keep a process
    // handle while checking its image. No window messages are sent by us.
    unsafe {
        let h = GetForegroundWindow();
        let mut pid = 0;
        let mut buf = [0u16; 512];
        if h.is_invalid()
            || IsIconic(h).as_bool()
            || GetWindowThreadProcessId(h, Some(&mut pid)) == 0
        {
            return Err("no foreground window");
        }
        let n = GetClassNameW(h, &mut buf) as usize;
        if !buf[..n].iter().copied().eq("CabinetWClass".encode_utf16()) {
            return Err("not Explorer");
        }
        let process = Owned(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|_| "process")?,
        );
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .map_err(|_| "image")?;
        let path = String::from_utf16(&buf[..len as usize]).map_err(|_| "image encoding")?;
        let n = GetWindowsDirectoryW(Some(&mut buf)) as usize;
        if n == 0 || n >= buf.len() {
            return Err("system directory");
        }
        let dir = String::from_utf16(&buf[..n]).map_err(|_| "directory encoding")?;
        if !path.eq_ignore_ascii_case(&format!(r"{dir}\explorer.exe")) {
            return Err("unexpected process image");
        }
        let n = GetWindowTextW(h, &mut buf) as usize;
        let title = String::from_utf16(&buf[..n]).map_err(|_| "caption")?;
        if !matches!(
            title.as_str(),
            "FolderMeterLab" | "FolderMeterLab - File Explorer" | "FolderMeterLab - Проводник"
        ) {
            return Err("lab title required");
        }
        let mut bounds = RECT::default();
        GetWindowRect(h, &mut bounds).map_err(|_| "window bounds")?;
        if logon(process.0)? != logon(GetCurrentProcess())? {
            return Err("different logon or session");
        }
        let mut born = FILETIME::default();
        GetProcessTimes(
            process.0,
            &mut born,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .map_err(|_| "process lifetime")?;
        Ok((
            Target {
                window: h,
                pid,
                rect: bounds,
                born,
            },
            process,
        ))
    }
}
fn name(item: &IUIAutomationElement) -> Check<String> {
    // SAFETY: the cached variant owns its BSTR for the duration of this call.
    // UIA's default empty string for unsupported properties is not evidence.
    unsafe {
        let value = item
            .GetCachedPropertyValueEx(UIA_NamePropertyId, true)
            .map_err(|_| "cached Name")?;
        let inner = &value.Anonymous.Anonymous;
        if inner.vt != VT_BSTR {
            return Err("Name unavailable");
        }
        let text = &inner.Anonymous.bstrVal;
        if text.len() > 256 {
            return Err("oversized Name");
        }
        String::from_utf16(text).map_err(|_| "name encoding")
    }
}
fn bounds(item: &IUIAutomationElement, pid: u32) -> Check<Bounds> {
    // SAFETY: reads only requested, cached properties on this MTA.
    unsafe {
        if item.CachedProcessId().map_err(|_| "cached PID")? as u32 != pid
            || item
                .CachedIsOffscreen()
                .map_err(|_| "cached visibility")?
                .as_bool()
        {
            return Err("foreign or offscreen element");
        }
        let r = item
            .CachedBoundingRectangle()
            .map_err(|_| "cached bounds")?;
        Ok(Bounds {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        })
    }
}
// A query owns just the filter and property list, never a UI element,
// rectangle or identity. FindAllBuildCache still produces fresh values.
struct Query {
    filter: IUIAutomationCondition,
    cache: IUIAutomationCacheRequest,
}
impl Query {
    fn new(api: &IUIAutomation2, kind: UIA_CONTROLTYPE_ID, children: bool) -> Check<Self> {
        // SAFETY: configured on the same MTA worker that executes the query.
        unsafe {
            let filter = api
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))
                .map_err(|_| "filter")?;
            let cache = api.CreateCacheRequest().map_err(|_| "UIA cache")?;
            for property in [
                UIA_NamePropertyId,
                UIA_ProcessIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_AutomationIdPropertyId,
            ] {
                cache.AddProperty(property).map_err(|_| "cache property")?;
            }
            cache
                .SetAutomationElementMode(AutomationElementMode_None)
                .map_err(|_| "cache-only mode")?;
            if children {
                cache
                    .SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
                    .map_err(|_| "cache scope")?;
            }
            Ok(Self { filter, cache })
        }
    }
    fn collect(&self, root: &IUIAutomationElement) -> Check<Vec<IUIAutomationElement>> {
        // SAFETY: the source and result remain local to the MTA.
        unsafe {
            let items = root
                .FindAllBuildCache(TreeScope_Descendants, &self.filter, &self.cache)
                .map_err(|_| "UIA query")?;
            let n = items.Length().map_err(|_| "count")?;
            if !(1..=32).contains(&n) {
                return Err("element budget");
            }
            (0..n)
                .map(|i| items.GetElement(i).map_err(|_| "cached element"))
                .collect()
        }
    }
}

pub struct Reader {
    headers: Query,
    rows: Query,
    api: IUIAutomation2,
    shell: shell::Worker,
    device: Option<volume::Volume>,
    trial: binding::Trial,
    // Struct fields drop in declaration order. Release all COM objects first.
    _guard: Apartment,
}
impl Reader {
    pub fn new() -> Check<Self> {
        // SAFETY: separate MTA thread. COM interfaces drop before the guard.
        unsafe {
            if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .0
                .is_null()
            {
                return Err("DPI");
            }
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|_| "COM")?;
        }
        let _guard = Apartment;
        let api: IUIAutomation2 =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
                .map_err(|_| "UIAutomation")?;
        unsafe {
            api.SetConnectionTimeout(500)
                .map_err(|_| "connection timeout")?;
            api.SetTransactionTimeout(500)
                .map_err(|_| "transaction timeout")?;
        }

        Ok(Self {
            headers: Query::new(&api, UIA_HeaderItemControlTypeId, false)?,
            rows: Query::new(&api, UIA_ListItemControlTypeId, true)?,
            api,
            shell: shell::Worker::new()?,
            device: None,
            trial: binding::Trial::default(),
            _guard,
        })
    }
    fn snapshot(&self, view: isize, pid: u32) -> Check<Layout> {
        // SAFETY: scoped to the visible Shell view; no desktop search, live
        // element references, input actions or calls to file handlers.
        unsafe {
            let root = self
                .api
                .ElementFromHandle(HWND(view as *mut _))
                .map_err(|_| "UIA view")?;
            let mut headers = Vec::new();
            for item in self.headers.collect(&root)? {
                headers.push(Header {
                    rect: bounds(&item, pid)?,
                    size_label: matches!(name(&item)?.as_str(), "Size" | "Размер"),
                });
            }
            let mut rows = Vec::new();
            for row in self.rows.collect(&root)? {
                let mut sizes = Vec::new();
                let children = row.GetCachedChildren().map_err(|_| "no cell data")?;
                let n = children.Length().map_err(|_| "child count")?;
                if !(1..=32).contains(&n) {
                    return Err("cell budget");
                }
                for i in 0..n {
                    let item = children.GetElement(i).map_err(|_| "cached cell")?;
                    let key = item.CachedAutomationId().map_err(|_| "cell identity")?;
                    if key.iter().copied().eq("System.Size".encode_utf16()) {
                        sizes.push((bounds(&item, pid)?, name(&item)?.is_empty()));
                    }
                }
                rows.push(Row {
                    name: name(&row)?,
                    rect: bounds(&row, pid)?,
                    sizes,
                });
            }
            Ok(Layout { headers, rows })
        }
    }

    pub fn capture(&mut self, overlay: bool) -> Check<folder_meter::overlay::Frame> {
        let (initial, _process) = foreground()?;
        let started = Instant::now();
        let target = match self.device {
            Some(original) => {
                volume::verify(original)?;
                original
            }
            None => volume::device()?,
        };
        let check = || -> Check<()> {
            if started.elapsed() >= binding::MAX_AGE || foreground()?.0 != initial {
                return Err("foreground changed or geometry expired");
            }
            volume::verify(target)
        };
        check()?;
        let first = self
            .shell
            .sample(initial.window.0 as isize, initial.pid, overlay)?;
        check()?;
        let a = self.snapshot(first.view, initial.pid)?;
        binding::bind(&first, &a)?;
        check()?;
        let b = self.snapshot(first.view, initial.pid)?;
        check()?;
        let last = self
            .shell
            .sample(initial.window.0 as isize, initial.pid, overlay)?;
        check()?;
        self.device = Some(target);
        let cells = self.trial.accept(first, &last, a, &b, started.elapsed())?;
        let RECT {
            left,
            top,
            right,
            bottom,
        } = initial.rect;
        Ok(folder_meter::overlay::Frame {
            window: initial.window.0 as isize,
            pid: initial.pid,
            born: (u64::from(initial.born.dwHighDateTime) << 32)
                | u64::from(initial.born.dwLowDateTime),
            rect: Bounds {
                left,
                top,
                right,
                bottom,
            },
            view: last.view,
            viewport: last.bounds,
            dpi: unsafe { GetDpiForWindow(initial.window) },
            cells,
        })
    }
}
pub fn measure() -> Check<[Bounds; 3]> {
    Ok(Reader::new()?.capture(false)?.cells)
}
#[cfg(test)]
mod tests {
    #[test]
    fn native_ui_automation_queries_initialize_and_release() {
        // No Explorer window, search or user interaction.
        for _ in 0..2 {
            let _reader = super::Reader::new().unwrap();
        }
    }
}
