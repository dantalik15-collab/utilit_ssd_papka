use crate::common::{Check, Owned};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, SystemInformation::GetWindowsDirectoryW, Threading::*, Variant::VARIANT},
        UI::{Accessibility::*, HiDpi::*, WindowsAndMessaging::*},
    },
    core::PWSTR,
};

pub const NAMES: [&str; 3] = ["FM-Codex", "FM-Dis", "FM-DXF"];
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed on this thread after successful initialization.
        unsafe { CoUninitialize() }
    }
}
fn foreground() -> Check<(HWND, u32, RECT)> {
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
        Ok((h, pid, bounds))
    }
}
fn snapshot(api: &IUIAutomation2, (h, pid, window): (HWND, u32, RECT)) -> Check<[RECT; 3]> {
    // SAFETY: all COM interfaces stay on their initializing MTA thread. All
    // results are fallible. Only fixed lab labels can leave this process.
    unsafe {
        let root = api.ElementFromHandle(h).map_err(|_| "UIA root")?;
        let collect = |kind: UIA_CONTROLTYPE_ID| -> Check<Vec<(String, RECT)>> {
            let filter = api
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))
                .map_err(|_| "filter")?;
            let items = root
                .FindAll(TreeScope_Descendants, &filter)
                .map_err(|_| "UIA query")?;
            let count = items.Length().map_err(|_| "item count")?;
            if !(1..=32).contains(&count) {
                return Err("expected small test view");
            }
            let mut list = Vec::new();
            for i in 0..count {
                let item = items.GetElement(i).map_err(|_| "element")?;
                if item
                    .CurrentIsOffscreen()
                    .map_err(|_| "visibility")?
                    .as_bool()
                {
                    continue;
                }
                if item.CurrentProcessId().map_err(|_| "element process")? as u32 != pid {
                    return Err("foreign element");
                }
                let name = String::from_utf16(&item.CurrentName().map_err(|_| "element name")?)
                    .map_err(|_| "name encoding")?;
                let rect = item.CurrentBoundingRectangle().map_err(|_| "bounds")?;
                if rect.left >= rect.right
                    || rect.top >= rect.bottom
                    || rect.left < window.left
                    || rect.right > window.right
                    || rect.top < window.top
                    || rect.bottom > window.bottom
                {
                    return Err("invalid or clipped element");
                }
                list.push((name, rect));
            }
            Ok(list)
        };
        let headers = collect(UIA_HeaderItemControlTypeId)?;
        let mut sizes = headers
            .iter()
            .filter(|(s, _)| matches!(s.as_str(), "Size" | "Размер"));
        let &(_, col) = sizes.next().ok_or("size column missing")?;
        if sizes.next().is_some() {
            return Err("ambiguous size header");
        }
        let rows = collect(UIA_ListItemControlTypeId)?;
        let mut result = [RECT::default(); 3];
        for (i, key) in NAMES.iter().enumerate() {
            let mut matches = rows.iter().filter(|(s, _)| s == key);
            let &(_, r) = matches.next().ok_or("missing lab row")?;
            if matches.next().is_some()
                || r.top < col.bottom
                || r.left > col.left
                || r.right < col.right
                || result[..i]
                    .iter()
                    .any(|a| a.top < r.bottom && r.top < a.bottom)
            {
                return Err("ambiguous or overlapping rows");
            }
            result[i] = RECT {
                left: col.left,
                right: col.right,
                top: r.top,
                bottom: r.bottom,
            };
        }
        Ok(result)
    }
}

pub fn measure() -> Check<[RECT; 3]> {
    // SAFETY: isolated worker thread, fresh apartment, no window ownership.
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
    let initial = foreground()?;
    // SAFETY: local UIAutomation in the initialized apartment.
    let api: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .map_err(|_| "UIAutomation")?;
    unsafe {
        api.SetConnectionTimeout(500)
            .map_err(|_| "connection timeout")?;
        api.SetTransactionTimeout(500)
            .map_err(|_| "transaction timeout")?;
    }
    let first = snapshot(&api, initial)?;
    if foreground()? != initial || snapshot(&api, initial)? != first || foreground()? != initial {
        return Err("unstable view");
    }
    Ok(first)
}
