//! Standalone demo or immutable lab report. No I/O in the UI thread.
use folder_meter::snapshot::{Folder, Snapshot};
use folder_meter::{Language, Level, Size, format_bytes};
use std::cell::{Cell, OnceCell};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{Result, w},
};

const GIB: u128 = 1 << 30;
const ROOT: [(&str, u128); 3] = [("Codex", 8 * GIB), ("Dis", 2 * GIB), ("DXF", 0)];
const SUB: [[(&str, u128); 3]; 3] = [
    [
        ("Projects", 5 * GIB),
        ("Assets", 5 * GIB / 2),
        ("Cache", GIB / 2),
    ],
    [
        ("Media", GIB),
        ("Documents", GIB * 3 / 4),
        ("Icons", GIB / 4),
    ],
    [("Drafts", 0), ("Models", 0), ("Exports", 0)],
];
#[derive(Clone, Copy, Default, PartialEq)]
struct View {
    folder: Option<usize>,
    row: usize,
    light: bool,
    report: bool,
}
const PAGE: usize = 3;
struct Prepared {
    level: Level,
    labels: Vec<String>,
}
impl Prepared {
    fn new(sizes: impl ExactSizeIterator<Item = u128>) -> Option<Self> {
        let mut level = Level::try_new(1, sizes.len(), 256 * 1024)?;
        let mut labels = Vec::with_capacity(sizes.len());
        for (i, size) in sizes.enumerate() {
            if !level.accept(level.ticket(i)?, Size::Complete(size)) {
                return None;
            }
            labels.push(format_bytes(size, Language::Ru));
        }
        Some(Self { level, labels })
    }
}
struct Report {
    snapshot: Snapshot,
    levels: Vec<Prepared>,
    heading: String,
}
impl Report {
    fn new(snapshot: Snapshot) -> Option<Self> {
        let folders = snapshot.folders();
        let levels = folders
            .iter()
            .map(|f| Prepared::new(f.children().iter().map(|&id| folders[id].total())))
            .collect::<Option<Vec<_>>>()?;
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let heading = format!(
            "СНИМОК  ·  {:02}.{:02}  {:02}:{:02}:{:02}",
            t.wDay, t.wMonth, t.wHour, t.wMinute, t.wSecond
        );
        Some(Self {
            snapshot,
            levels,
            heading,
        })
    }
    fn current(&self, v: View) -> &Folder {
        &self.snapshot.folders()[v.folder.unwrap_or(0)]
    }
    fn child(&self, v: View, row: usize) -> Option<usize> {
        self.current(v).children().get(row).copied()
    }
    fn input(&self, v: &mut View, key: usize) {
        let dir = self.current(*v);
        let count = dir.children().len();
        match key {
            13 => {
                if let Some(id) = self.child(*v, v.row) {
                    v.folder = Some(id);
                    v.row = 0;
                }
            }
            8 | 27 => {
                if let Some((parent, row)) = dir.parent() {
                    v.folder = (parent != 0).then_some(parent);
                    v.row = row;
                }
            }
            38 => v.row = v.row.saturating_sub(1),
            40 => v.row = (v.row + 1).min(count.saturating_sub(1)),
            33 => v.row = v.row.saturating_sub(PAGE),
            34 => v.row = (v.row + PAGE).min(count.saturating_sub(1)),
            36 => v.row = 0,
            35 => v.row = count.saturating_sub(1),
            _ => {}
        }
    }
}
thread_local! {
    static REPORT:OnceCell<Report>=const {OnceCell::new()};
    static STATE:Cell<View>=Cell::default();
    static EXAMPLES:[Option<Prepared>;4]=[&ROOT,&SUB[0],&SUB[1],&SUB[2]].map(|rows|Prepared::new(rows.iter().map(|r|r.1)));
}

fn color(hex: u32) -> COLORREF {
    COLORREF(hex.swap_bytes() >> 8)
}
fn scale(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
}
struct Canvas {
    dc: HDC,
    dpi: i32,
}
impl Canvas {
    fn px(&self, n: i32) -> i32 {
        scale(n, self.dpi)
    }
    fn rect(&self, x: i32, y: i32, width: i32, height: i32) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + width),
            bottom: self.px(y + height),
        }
    }
    fn block(&self, r: RECT, radius: i32, hex: u32) {
        if r.right <= r.left {
            return;
        }
        // SAFETY: dc is live during WM_PAINT. Restore selected objects before deletion.
        unsafe {
            let brush = CreateSolidBrush(color(hex));
            if brush.is_invalid() {
                return;
            }
            if radius == 0 || r.right - r.left < self.px(2 * radius) {
                FillRect(self.dc, &r, brush);
            } else {
                let b = SelectObject(self.dc, brush.into());
                let p = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let d = self.px(radius * 2);
                let _ = RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d);
                SelectObject(self.dc, p);
                SelectObject(self.dc, b);
            }
            let _ = DeleteObject(brush.into());
        }
    }
    fn text(&self, mut r: RECT, s: &str, hex: u32, pt: i32, right: bool) {
        let mut buf: Vec<_> = s.encode_utf16().collect();
        // SAFETY: DrawTextW uses a local UTF-16 buffer and no DT_MODIFYSTRING.
        unsafe {
            let font = CreateFontW(
                -self.px(pt),
                0,
                0,
                0,
                if pt >= 18 { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            if font.is_invalid() {
                return;
            }
            let old = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, color(hex));
            SetBkMode(self.dc, TRANSPARENT);
            DrawTextW(
                self.dc,
                &mut buf,
                &mut r,
                DT_VCENTER
                    | DT_SINGLELINE
                    | DT_NOPREFIX
                    | DT_END_ELLIPSIS
                    | if right { DT_RIGHT } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
        }
    }
    fn draw(&self, bounds: RECT, v: View) {
        if v.report {
            REPORT.with(|report| {
                if let Some(r) = report.get() {
                    self.table(bounds, v, &r.levels[v.folder.unwrap_or(0)], Some(r));
                }
            });
        } else {
            EXAMPLES.with(|sets| {
                if let Some(data) = &sets[v.folder.map_or(0, |i| i + 1)] {
                    self.table(bounds, v, data, None);
                }
            });
        }
    }
    fn table(&self, bounds: RECT, v: View, data: &Prepared, report: Option<&Report>) {
        let (bg, fg, muted, line, selected, track, fill) = if v.light {
            (
                0xffffff, 0x231f23, 0x645d62, 0xeee9eb, 0xf9f3f5, 0xf0dfe3, 0x993f55,
            )
        } else {
            (
                0x1d1c20, 0xf9f7f8, 0xbfb9c0, 0x39363b, 0x30292f, 0x49343b, 0xce7485,
            )
        };
        let rect = |x, y, w, h| self.rect(x, y, w, h);
        self.block(bounds, 0, bg);
        let title = if let Some(r) = report {
            r.current(v).name()
        } else {
            v.folder.map_or("Размер папок", |i| ROOT[i].0)
        };
        self.text(rect(28, 16, 280, 40), title, fg, 23, false);
        self.text(
            rect(310, 16, 262, 40),
            report.map_or("ДЕМОНСТРАЦИЯ  /  01", |r| r.heading.as_str()),
            muted,
            13,
            true,
        );
        self.text(
            rect(28, 60, 270, 30),
            if v.folder.is_some() {
                "‹  Назад"
            } else {
                "Имя"
            },
            muted,
            14,
            false,
        );
        self.text(rect(332, 60, 240, 30), "Размер", muted, 14, true);
        self.block(rect(28, 95, 544, 1), 0, line);
        let width = self.px(112) as u32;
        let first = v.row / PAGE * PAGE;
        if data.labels.is_empty() {
            self.text(
                rect(28, 148, 544, 40),
                "Вложенных папок нет",
                muted,
                16,
                false,
            );
        }
        for i in first..(first + PAGE).min(data.labels.len()) {
            let name = if let Some(r) = report {
                r.snapshot.folders()[r.current(v).children()[i]].name()
            } else {
                v.folder.map_or(ROOT, |folder| SUB[folder])[i].0
            };
            let y = 104 + (i - first) as i32 * 48;
            if i == v.row {
                self.block(rect(14, y, 572, 46), 8, selected);
                self.block(rect(14, y + 11, 3, 24), 1, fill);
            }
            self.block(rect(29, y + 14, 11, 8), 2, 0xe3a43e);
            self.block(rect(29, y + 17, 21, 14), 2, 0xf1ba48);
            self.block(rect(29, y + 20, 21, 11), 2, 0xffd675);
            self.text(rect(64, y, 276, 46), name, fg, 16, false);
            let mut r = rect(352, y + 20, 112, 6);
            r.right = r.left + width as i32;
            self.block(r, 3, track);
            if let Some(bar) = data.level.bar(i, width) {
                r.right = r.left + bar.pixels as i32;
                self.block(r, 3, fill);
            }
            self.text(rect(472, y, 100, 46), &data.labels[i], fg, 16, true);
        }
        self.block(rect(28, 258, 544, 1), 0, line);
        let details = rect(28, 269, 544, 28);
        let hint = rect(28, 296, 544, 26);
        if let Some(r) = report {
            let folder = r.current(v);
            let line = if let Some(id) = r.child(v, v.row) {
                let selected = &r.snapshot.folders()[id];
                let count = folder.children().len();
                let mut line = format!("{} из {}   ·   {} Б", v.row + 1, count, selected.total());
                if v.folder.is_some() {
                    line.push_str(&format!(
                        "   ·   Файлы здесь  {}",
                        format_bytes(folder.direct(), Language::Ru)
                    ));
                }
                line
            } else {
                format!("Файлы в этой папке   ·   {} Б", folder.direct())
            };
            self.text(details, &line, muted, 14, false);
            self.text(
                hint,
                "↑ ↓ выбор   ·   Enter открыть   ·   Backspace назад   ·   T тема",
                muted,
                14,
                false,
            );
        } else {
            self.text(
                details,
                if v.folder.is_none() {
                    "Двойной щелчок или Enter — открыть папку     ·     T — тема"
                } else {
                    "Backspace — назад     ·     T — тема"
                },
                muted,
                14,
                false,
            );
            self.text(
                hint,
                "Пример с заданными размерами. Диск не сканируется.",
                muted,
                14,
                false,
            );
        }
    }
}

fn paint(h: HWND) {
    // SAFETY: paint and offscreen resources are scoped to this message.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        if dc.is_invalid() {
            return;
        }
        let mut r = RECT::default();
        if GetClientRect(h, &mut r).is_ok() && r.right > 0 && r.bottom > 0 {
            let buffer = CreateCompatibleDC(Some(dc));
            let bitmap = CreateCompatibleBitmap(dc, r.right, r.bottom);
            let dpi = GetDpiForWindow(h) as i32;
            if !buffer.is_invalid() && !bitmap.is_invalid() {
                let old = SelectObject(buffer, bitmap.into());
                Canvas { dc: buffer, dpi }.draw(r, STATE.get());
                let _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(buffer), 0, 0, SRCCOPY);
                SelectObject(buffer, old);
            } else {
                Canvas { dc, dpi }.draw(r, STATE.get());
            }
            if !bitmap.is_invalid() {
                let _ = DeleteObject(bitmap.into());
            }
            if !buffer.is_invalid() {
                let _ = DeleteDC(buffer);
            }
        }
        let _ = EndPaint(h, &ps);
    }
}
fn resize(h: HWND, dpi: i32) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: scale(600, dpi),
        bottom: scale(338, dpi),
    };
    // SAFETY: fixed client size, no pointer from message data is dereferenced.
    unsafe {
        if AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), dpi as u32).is_ok() {
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
unsafe extern "system" fn procedure(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let mut v = STATE.get();
    let mut key = 0;
    match msg {
        WM_PAINT => {
            paint(h);
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_DPICHANGED => resize(h, unsafe { GetDpiForWindow(h) } as i32),
        WM_KEYDOWN => key = w.0,
        WM_MOUSEWHEEL if v.report => key = if (w.0 >> 16) as i16 > 0 { 38 } else { 40 },
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let dpi = unsafe { GetDpiForWindow(h) }.max(1) as i32;
            let x = (l.0 as i16 as i32) * 96 / dpi;
            let y = ((l.0 >> 16) as i16 as i32) * 96 / dpi;
            if (104..248).contains(&y) {
                let row = v.row / PAGE * PAGE + ((y - 104) / 48) as usize;
                if v.report && !REPORT.with(|r| r.get().is_some_and(|r| r.child(v, row).is_some()))
                {
                    return LRESULT(0);
                }
                v.row = row;
                if msg == WM_LBUTTONDBLCLK {
                    key = 13;
                }
            } else if (60..90).contains(&y) && x < 124 {
                key = 8;
            }
        }
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    }
    if v.report && key != 84 {
        REPORT.with(|r| {
            if let Some(r) = r.get() {
                r.input(&mut v, key);
            }
        });
    } else {
        match key {
            38 => v.row = (v.row + 2) % 3,
            40 => v.row = (v.row + 1) % 3,
            84 => v.light = !v.light,
            13 if !v.report && v.folder.is_none() => {
                v.folder = Some(v.row);
                v.row = 0;
            }
            8 | 27 => {
                if let Some(i) = v.folder.take() {
                    v.row = i;
                }
            }
            _ => {}
        }
    }
    if v != STATE.get() || msg == WM_DPICHANGED {
        STATE.set(v);
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
    LRESULT(0)
}

pub fn run(report: Option<Snapshot>) -> Result<()> {
    if let Some(snapshot) = report {
        let data = Report::new(snapshot)
            .ok_or_else(|| windows::core::Error::from_hresult(E_OUTOFMEMORY))?;
        REPORT
            .with(|slot| slot.set(data).map_err(|_| ()))
            .map_err(|_| windows::core::Error::from_hresult(E_UNEXPECTED))?;
        STATE.set(View {
            report: true,
            ..View::default()
        });
    }
    // SAFETY: one UI thread with its own window, class, and message loop.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: w!("FolderMeterPreview"),
            lpfnWndProc: Some(procedure),
            style: CS_DBLCLKS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            if STATE.get().report {
                w!("Размер папок  ·  Снимок NTFS")
            } else {
                w!("Размер папок  ·  Демо")
            },
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            600,
            338,
            None,
            None,
            Some(instance),
            None,
        )?;
        resize(h, GetDpiForWindow(h) as i32);
        let _ = ShowWindow(h, SW_SHOW);
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => return Ok(()),
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_meter::{scan::Reading, snapshot::Builder};
    fn complete(sizes: [u128; 3]) -> [Reading; 3] {
        sizes.map(|size| Reading {
            size: Size::Complete(size),
            ..Reading::default()
        })
    }
    #[test]
    fn report_navigates_multiple_pages_and_restores_selection() {
        let mut builder = Builder::lab();
        for n in 1..=5 {
            let id = builder.enter(1, &[48 + n]).unwrap();
            builder.add_file(id, n.into()).unwrap();
        }
        let r = Report::new(builder.finish(complete([15, 0, 0])).unwrap()).unwrap();
        let mut v = View {
            report: true,
            ..View::default()
        };
        r.input(&mut v, 13);
        assert_eq!(v.folder, Some(1));
        r.input(&mut v, 34);
        assert_eq!(v.row, 3);
        assert_eq!(r.levels[1].level.bar(3, 150).unwrap().pixels, 40);
        r.input(&mut v, 40);
        r.input(&mut v, 13);
        assert_eq!(r.current(v).direct(), 5);
        assert!(r.current(v).children().is_empty());
        r.input(&mut v, 13);
        r.input(&mut v, 8);
        assert_eq!((v.folder, v.row), (Some(1), 4));
        r.input(&mut v, 27);
        assert_eq!((v.folder, v.row), (None, 0));
    }
    #[test]
    fn native_report_paints_proportional_bars_on_memory_bitmap() {
        let mut b = Builder::lab();
        b.add_file(1, 8192).unwrap();
        b.add_file(2, 2048).unwrap();
        let r = Report::new(b.finish(complete([8192, 2048, 0])).unwrap()).unwrap();
        assert_eq!(r.levels[0].labels, ["8 КиБ", "2 КиБ", "0 Б"]);
        // SAFETY: local memory DC with a 32-bit DIB. No screen pixels or
        // Explorer windows are accessed. Restore the DC before cleanup.
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 600;
            info.bmiHeader.biHeight = -338;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut pixels = std::ptr::null_mut();
            let bmp =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0).unwrap();
            let previous = SelectObject(dc, bmp.into());
            let canvas = Canvas { dc, dpi: 96 };
            let mut actual = vec![];
            for light in [false, true] {
                canvas.table(
                    canvas.rect(0, 0, 600, 338),
                    View {
                        report: true,
                        light,
                        ..View::default()
                    },
                    &r.levels[0],
                    Some(&r),
                );
                for (x, y) in [(385, 127), (450, 127), (360, 175), (385, 175), (360, 223)] {
                    actual.push(GetPixel(dc, x, y));
                }
            }
            SelectObject(dc, previous);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            assert_eq!(
                actual,
                [
                    0xce7485, 0x49343b, 0xce7485, 0x49343b, 0x49343b, 0x993f55, 0xf0dfe3, 0x993f55,
                    0xf0dfe3, 0xf0dfe3
                ]
                .map(color)
            );
        }
    }
}
