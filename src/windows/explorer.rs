use crate::{
    common::{Check, Owned},
    shell, volume,
};
pub use folder_meter::binding::NAMES;
use folder_meter::binding::{
    self, Bounds, Header, Layout, MAX_RUNTIME_WORDS, Row, RuntimeId, SizeCell,
};
use folder_meter::lab::LabLevel;
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{
            Com::*,
            Ole::{
                SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetElemsize, SafeArrayGetLBound,
                SafeArrayGetUBound, SafeArrayGetVartype,
            },
            SystemInformation::GetWindowsDirectoryW,
            Threading::*,
            Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4},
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
    born: u64,
}
fn created(process: HANDLE) -> Check<u64> {
    let mut time = FILETIME::default();
    // SAFETY: the caller holds a process handle with query access.
    unsafe {
        GetProcessTimes(
            process,
            &mut time,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
    }
    .map_err(|_| "process lifetime")?;
    Ok((u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime))
}

/// Keep the validated process object alive throughout the window trial.
/// A replacement with the same numeric PID cannot inherit this wait handle.
pub fn pin_process(pid: u32, born: u64) -> Check<Owned> {
    // SAFETY: read and wait rights only. The handle is never inherited.
    let process = Owned(
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }
        .map_err(|_| "process watch")?,
    );
    if created(process.0)? != born || unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
        return Err("Explorer process changed");
    }
    Ok(process)
}
fn foreground(level: LabLevel) -> Check<(Target, Owned)> {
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
        let mut bounds = RECT::default();
        GetWindowRect(h, &mut bounds).map_err(|_| "window bounds")?;
        if logon(process.0)? != logon(GetCurrentProcess())? {
            return Err("different logon or session");
        }
        // Recheck the window owner after image and logon checks, before
        // asking for a caption. A handle may disappear or be recycled.
        let mut current_pid = 0;
        if GetForegroundWindow() != h
            || GetWindowThreadProcessId(h, Some(&mut current_pid)) == 0
            || current_pid != pid
        {
            return Err("foreground owner changed");
        }
        let n = GetWindowTextW(h, &mut buf) as usize;
        let title = String::from_utf16(&buf[..n]).map_err(|_| "caption")?;
        if !level.title_matches(&title) {
            return Err("lab title required");
        }
        let born = created(process.0)?;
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
fn decode_id(value: &VARIANT) -> Check<RuntimeId> {
    // SAFETY: the cached VARIANT owns this SAFEARRAY. Check the discriminator
    // before inspecting the union. No array pointer escapes this call.
    unsafe {
        let inner = &value.Anonymous.Anonymous;
        if inner.vt != (VT_ARRAY | VT_I4) {
            return Err("RuntimeId unavailable");
        }
        let array = inner.Anonymous.parray;
        if array.is_null()
            || SafeArrayGetDim(array) != 1
            || SafeArrayGetVartype(array).map_err(|_| "RuntimeId type")? != VT_I4
            || SafeArrayGetElemsize(array) as usize != size_of::<i32>()
            || SafeArrayGetLBound(array, 1).map_err(|_| "RuntimeId bounds")? != 0
        {
            return Err("RuntimeId shape");
        }
        let end = SafeArrayGetUBound(array, 1).map_err(|_| "RuntimeId bounds")?;
        if !(0..MAX_RUNTIME_WORDS as i32).contains(&end) {
            return Err("unsupported RuntimeId length");
        }
        let mut words = [0; MAX_RUNTIME_WORDS];
        let used = &mut words[..=end as usize];
        for (i, word) in used.iter_mut().enumerate() {
            // Verified one dimension and an element type and size of i32 above.
            SafeArrayGetElement(array, &(i as i32), std::ptr::from_mut(word).cast())
                .map_err(|_| "RuntimeId element")?;
        }
        RuntimeId::new(used)
    }
}
fn runtime_id(item: &IUIAutomationElement) -> Check<RuntimeId> {
    // SAFETY: read the same cache as the coordinates, never a later live ID.
    let value = unsafe { item.GetCachedPropertyValueEx(UIA_RuntimeIdPropertyId, true) }
        .map_err(|_| "cached RuntimeId")?;
    decode_id(&value)
}
fn explicitly_onscreen(offscreen: &VARIANT) -> bool {
    // SAFETY: inspect the union only for an inline VT_BOOL. A provider
    // missing this property must not look like a reported VARIANT_FALSE.
    unsafe {
        let inner = &offscreen.Anonymous.Anonymous;
        inner.vt == VT_BOOL && inner.Anonymous.boolVal == VARIANT_FALSE
    }
}

fn bounds(item: &IUIAutomationElement, pid: u32) -> Check<Bounds> {
    // SAFETY: reads only requested, cached properties on this MTA.
    unsafe {
        if item.CachedProcessId().map_err(|_| "cached PID")? as u32 != pid
            || !explicitly_onscreen(
                &item
                    .GetCachedPropertyValueEx(UIA_IsOffscreenPropertyId, true)
                    .map_err(|_| "cached visibility")?,
            )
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
// The Shell sample fixes both budgets before we read any cell. UIA can
// interleave roles, so never infer a role from the position in the result.
fn split_items<T>(
    columns: usize,
    count: i32,
    mut get: impl FnMut(i32) -> Check<(UIA_CONTROLTYPE_ID, T)>,
) -> Check<(Vec<T>, Vec<T>)> {
    if !(2..=32).contains(&columns) || count != (columns + NAMES.len()) as i32 {
        return Err("element budget");
    }
    let mut headers = Vec::with_capacity(columns);
    let mut rows = Vec::with_capacity(NAMES.len());
    for i in 0..count {
        let (kind, item) = get(i)?;
        if kind == UIA_HeaderItemControlTypeId && headers.len() < columns {
            headers.push(item);
        } else if kind == UIA_ListItemControlTypeId && rows.len() < NAMES.len() {
            rows.push(item);
        } else {
            return Err("unexpected view membership");
        }
    }
    Ok((headers, rows))
}

// Reuse the query definition only. Each snapshot gets a fresh result.
struct Query {
    filter: IUIAutomationCondition,
    cache: IUIAutomationCacheRequest,
    searches: u32,
    search_time: Duration,
}
impl Query {
    fn new(api: &IUIAutomation2) -> Check<Self> {
        // SAFETY: configured on the same MTA worker that executes the query.
        unsafe {
            let condition = |kind: UIA_CONTROLTYPE_ID| {
                api.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0))
                    .map_err(|_| "filter")
            };
            let headers = condition(UIA_HeaderItemControlTypeId)?;
            let rows = condition(UIA_ListItemControlTypeId)?;
            let filter = api
                .CreateOrCondition(&headers, &rows)
                .map_err(|_| "combined filter")?;
            let cache = api.CreateCacheRequest().map_err(|_| "UIA cache")?;
            for property in [
                UIA_ControlTypePropertyId,
                UIA_RuntimeIdPropertyId,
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
            cache
                .SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
                .map_err(|_| "cache scope")?;
            Ok(Self {
                filter,
                cache,
                searches: 0,
                search_time: Duration::ZERO,
            })
        }
    }
    fn collect(
        &mut self,
        root: &IUIAutomationElement,
        columns: usize,
    ) -> Check<(Vec<IUIAutomationElement>, Vec<IUIAutomationElement>)> {
        // SAFETY: the source and result remain local to the MTA.
        unsafe {
            self.searches += 1;
            let start = Instant::now();
            let items = root
                .FindAllBuildCache(TreeScope_Descendants, &self.filter, &self.cache)
                .map_err(|_| "UIA query")?;
            self.search_time += start.elapsed();
            let n = items.Length().map_err(|_| "count")?;
            split_items(columns, n, |i| {
                let item = items.GetElement(i).map_err(|_| "cached element")?;
                let kind = item.CachedControlType().map_err(|_| "cached role")?;
                Ok((kind, item))
            })
        }
    }
}

pub struct Reader {
    level: LabLevel,
    query: Query,
    api: IUIAutomation2,
    shell: shell::Worker,
    device: Option<volume::Volume>,
    trial: binding::Trial,
    // Preserve the exact pre-subscription target until the first capture.
    initial: Option<(Target, Owned)>,
    // Struct fields drop in declaration order. Release all COM objects first.
    _guard: Apartment,
}
impl Reader {
    pub fn new(level: LabLevel) -> Check<Self> {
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
            query: Query::new(&api)?,
            api,
            level,
            shell: shell::Worker::new(level)?,
            device: None,
            trial: binding::Trial::default(),
            initial: None,
            _guard,
        })
    }
    pub fn for_overlay(level: LabLevel) -> Check<(Self, u32, u64)> {
        let mut reader = Self::new(level)?;
        let (target, process) = foreground(level)?;
        reader.initial = Some((target, process));
        Ok((reader, target.pid, target.born))
    }

    fn snapshot(
        &mut self,
        shell: &binding::Shell,
        pid: u32,
        active: &dyn Fn() -> Check<()>,
    ) -> Check<Layout> {
        // SAFETY: scoped to the visible Shell view; no desktop search, live
        // element references, input actions or calls to file handlers.
        unsafe {
            let root = self
                .api
                .ElementFromHandle(HWND(shell.view as *mut _))
                .map_err(|_| "UIA view")?;
            active()?;
            let (header_items, row_items) = self.query.collect(&root, shell.columns)?;
            let mut headers = Vec::with_capacity(header_items.len());
            for item in header_items {
                headers.push(Header {
                    id: runtime_id(&item)?,
                    rect: bounds(&item, pid)?,
                    size_label: matches!(name(&item)?.as_str(), "Size" | "Размер"),
                });
            }
            let mut rows = Vec::with_capacity(row_items.len());
            for row in row_items {
                let mut sizes = Vec::with_capacity(1);
                let children = row.GetCachedChildren().map_err(|_| "no cell data")?;
                let n = children.Length().map_err(|_| "child count")?;
                if !(1..=32).contains(&n) {
                    return Err("cell budget");
                }
                for i in 0..n {
                    let item = children.GetElement(i).map_err(|_| "cached cell")?;
                    let key = item.CachedAutomationId().map_err(|_| "cell identity")?;
                    if key.iter().copied().eq("System.Size".encode_utf16()) {
                        if !sizes.is_empty() {
                            return Err("duplicate System.Size cell");
                        }
                        sizes.push(SizeCell {
                            id: runtime_id(&item)?,
                            rect: bounds(&item, pid)?,
                            empty: name(&item)?.is_empty(),
                        });
                    }
                }
                rows.push(Row {
                    id: runtime_id(&row)?,
                    name: name(&row)?,
                    rect: bounds(&row, pid)?,
                    sizes,
                });
            }
            Ok(Layout { headers, rows })
        }
    }

    // Share the UIA decoder between overlay and diagnostic captures.
    // The borrowed guard is synchronous and requires no heap allocation.
    pub fn capture(
        &mut self,
        overlay: bool,
        active: &dyn Fn() -> Check<()>,
    ) -> Check<folder_meter::overlay::Frame> {
        // The window can go away while a provider is answering. Never
        // start another capture stage after observing cancellation.
        active()?;
        let started = Instant::now();
        let (initial, _process) = match self.initial.take() {
            Some(original) => original,
            None => foreground(self.level)?,
        };
        active()?;
        let target = match self.device {
            Some(original) => {
                volume::verify(original)?;
                original
            }
            None => volume::device()?,
        };
        let level = self.level;
        let check = || -> Check<()> {
            active()?;
            if started.elapsed() >= binding::MAX_AGE || foreground(level)?.0 != initial {
                return Err("foreground changed or geometry expired");
            }
            active()?;
            volume::verify(target)?;
            active()
        };
        check()?;
        let first = self
            .shell
            .sample(initial.window.0 as isize, initial.pid, overlay, started)?;
        check()?;
        let a = self.snapshot(&first, initial.pid, active)?;
        binding::bind(&first, &a)?;
        check()?;
        let b = self.snapshot(&first, initial.pid, active)?;
        check()?;
        let last = self
            .shell
            .sample(initial.window.0 as isize, initial.pid, overlay, started)?;
        check()?;
        self.device = Some(target);
        // SAFETY: query only the foreground window just revalidated above.
        let dpi = unsafe { GetDpiForWindow(initial.window) };
        if !(96..=480).contains(&dpi) {
            return Err("unsupported display or font");
        }
        let cells = self.trial.accept(first, &last, a, &b, started.elapsed())?;
        let RECT {
            left,
            top,
            right,
            bottom,
        } = initial.rect;
        Ok(folder_meter::overlay::Frame {
            level: last.level,
            window: initial.window.0 as isize,
            pid: initial.pid,
            born: initial.born,
            rect: Bounds {
                left,
                top,
                right,
                bottom,
            },
            view: last.view,
            viewport: last.bounds,
            row_spans: b.row_spans()?,
            dpi,
            cells,
        })
    }
}
pub struct Measurement {
    pub cells: [Bounds; 3],
    pub elapsed: Duration,
    pub searches: u32,
    pub search_time: Duration,
}
pub fn measure(level: LabLevel) -> Check<Measurement> {
    // Exercise a renewal without creating a popup. Reject different geometry
    // or a new process even when both individual captures look consistent.
    let clock = Instant::now();
    let mut reader = Reader::new(level)?;
    let first = reader.capture(false, &|| Ok(()))?;
    let process = pin_process(first.pid, first.born)?;
    let second_start = clock.elapsed();
    if second_start >= binding::MAX_AGE {
        return Err("initial capture expired");
    }
    let next = reader.capture(false, &|| Ok(()))?;
    // SAFETY: the process object remains owned across both observations.
    if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
        return Err("Explorer process ended");
    }
    let elapsed = clock.elapsed();
    folder_meter::overlay::renew(&first, &next, Duration::ZERO, second_start, elapsed)?;
    Ok(Measurement {
        cells: next.cells,
        elapsed,
        searches: reader.query.searches,
        search_time: reader.query.search_time,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_combined_query_is_cache_only_and_one_level_deep() {
        use windows::core::Interface;
        // SAFETY: this test owns its MTA initialization and uses no desktop element.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _guard = Apartment;
            let api: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let query = Query::new(&api).unwrap();
            let condition = query.filter.cast::<IUIAutomationOrCondition>().unwrap();
            assert_eq!(condition.ChildCount().unwrap(), 2);
            assert_eq!(
                query.cache.AutomationElementMode().unwrap(),
                AutomationElementMode_None
            );
            assert_eq!(
                query.cache.TreeScope().unwrap().0,
                TreeScope_Element.0 | TreeScope_Children.0
            );
            assert_eq!(query.searches, 0);
        }
    }
    #[test]
    fn mixed_items_preserve_each_role_in_provider_order() {
        let h = UIA_HeaderItemControlTypeId;
        let r = UIA_ListItemControlTypeId;
        let kinds = [r, h, r, r, h];
        let split = split_items(2, 5, |i| Ok((kinds[i as usize], i))).unwrap();
        assert_eq!(split, (vec![1, 4], vec![0, 2, 3]));
        let (headers, rows) = split_items(32, 35, |i| Ok((if i < 32 { h } else { r }, i))).unwrap();
        assert_eq!(headers.len(), 32);
        assert_eq!(rows, [32, 33, 34]);
    }
    #[test]
    fn mixed_items_reject_drift_before_cell_reads() {
        for (columns, count) in [
            (0, 3),
            (1, 4),
            (2, -1),
            (2, 4),
            (2, 6),
            (33, 36),
            (usize::MAX, 0),
        ] {
            assert!(
                split_items::<()>(columns, count, |_| panic!("unexpected element read")).is_err()
            );
        }
        let h = UIA_HeaderItemControlTypeId;
        let r = UIA_ListItemControlTypeId;
        for kinds in [
            [h, h, h, r, r],
            [r, r, r, r, h],
            [h, h, r, r, UIA_ButtonControlTypeId],
        ] {
            assert!(split_items(2, 5, |i| Ok((kinds[i as usize], i))).is_err());
        }
        assert_eq!(
            split_items::<()>(2, 5, |_| Err("cached role")),
            Err("cached role")
        );
    }
    #[test]
    fn native_lifetime_check_rejects_recycled_pid() {
        // SAFETY: pseudo-handle for this test process.
        let born = created(unsafe { GetCurrentProcess() }).unwrap();
        let pid = std::process::id();
        let live = pin_process(pid, born).unwrap();
        assert_eq!(unsafe { WaitForSingleObject(live.0, 0) }, WAIT_TIMEOUT);
        assert!(matches!(
            pin_process(pid, born ^ 1),
            Err("Explorer process changed")
        ));
    }
    #[test]
    fn native_visibility_requires_explicit_boolean_false() {
        assert!(explicitly_onscreen(&VARIANT::from(false)));
        assert!(!explicitly_onscreen(&VARIANT::from(true)));
        assert!(!explicitly_onscreen(&VARIANT::from(0i32)));
        assert!(!explicitly_onscreen(&VARIANT::default()));
        assert!(!explicitly_onscreen(&VARIANT::from("false")));
    }
    #[test]
    fn native_runtime_id_preserves_signed_words_and_rejects_non_arrays() {
        use windows::Win32::System::Variant::InitVariantFromInt32Array;
        assert!(decode_id(&VARIANT::default()).is_err());
        assert!(decode_id(&VARIANT::from(42i32)).is_err());
        for n in [2, 5, MAX_RUNTIME_WORDS, MAX_RUNTIME_WORDS + 1] {
            let mut input = vec![-1; n];
            input[0] = i32::MIN;
            input[n - 1] = i32::MAX;
            // SAFETY: the API copies the valid input into an owned VARIANT.
            let v = unsafe { InitVariantFromInt32Array(&input) }.unwrap();
            assert_eq!(decode_id(&v), RuntimeId::new(&input));
        }
    }
    #[test]
    fn native_revoked_capture_skips_foreground_and_uia() {
        std::thread::spawn(|| {
            let mut reader = super::Reader::new(LabLevel::ROOT).unwrap();
            assert_eq!(
                reader.capture(true, &|| Err("cancelled before capture")),
                Err("cancelled before capture")
            );
            assert_eq!(reader.query.searches, 0);
        })
        .join()
        .unwrap();
    }
    #[test]
    fn native_ui_automation_queries_initialize_and_release() {
        // No Explorer window, search or user interaction.
        for _ in 0..2 {
            let _reader = super::Reader::new(LabLevel::ROOT).unwrap();
        }
    }
}
