//! Standalone demo or progressive NTFS report. Filesystem work stays off the UI thread.
use folder_meter::snapshot::{Folder, Snapshot};
use folder_meter::{ByteSize, Language, Level, Size, format_bytes, label::Label};
use folder_meter::{
    binding::NAMES,
    lab::{LabLevel, Selection},
    progress::{Job, Preview, Scan, Update},
    scan::{Reading, Schedule},
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    rc::Rc,
    sync::Arc,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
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
    largest_first: bool,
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
// A terminal notice contains no browsable tree or file names. Even the
// partial byte count is shown only in details with an explicit qualifier.
struct Notice {
    heading: String,
    data: Prepared,
    details: [String; 3],
    hint: &'static str,
}

impl Notice {
    fn summary(rows: [Reading; 3]) -> Option<Self> {
        let mut level = Level::try_new(1, 3, 1024)?;
        let mut labels = Vec::with_capacity(3);
        for (i, r) in rows.iter().enumerate() {
            if !level.accept(level.ticket(i)?, r.size) {
                return None;
            }
            labels.push(match r.size {
                Size::Complete(n) => format_bytes(n, Language::Ru),
                Size::Partial(_) => "Частично".into(),
                Size::Denied => "Нет доступа".into(),
                Size::Limited => "Лимит".into(),
                _ => return None,
            });
        }
        let scaled = (0..3).any(|i| level.bar(i, 112).is_some());
        let details = rows.map(|r| match r.size {
            Size::Complete(n) => format!("Полностью измерено   ·   {n} Б"),
            Size::Partial(n) => {
                let other = r.skipped.saturating_sub(r.denied);
                let mut line = if n == 0 {
                    "Частично".into()
                } else {
                    format!("Учтено {}", format_bytes(n, Language::Ru))
                };
                if r.denied != 0 {
                    line.push_str(&format!("  ·  Нет доступа {}", r.denied));
                }
                if other != 0 {
                    line.push_str(&format!("  ·  Исключено {}", other));
                }
                line
            }
            Size::Denied => "Нет доступа к содержимому папки".into(),
            _ => "Достигнут предел глубины или числа записей".into(),
        });
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        Some(Self {
            heading: format!(
                "НЕПОЛНЫЙ СНИМОК  ·  {:02}:{:02}:{:02}",
                t.wHour, t.wMinute, t.wSecond
            ),
            data: Prepared { level, labels },
            details,
            hint: if rows.iter().any(|r| r.hard_links != 0) {
                if scaled {
                    "≈ Доли полных папок  ·  Жёсткие ссылки учтены по именам  ·  F5"
                } else {
                    "Жёсткие ссылки учтены по именам  ·  F5 обновить"
                }
            } else if scaled {
                "≈ Доли среди полностью измеренных папок   ·   ↑ ↓   ·   F5 повторить"
            } else {
                "Сравнение недоступно   ·   ↑ ↓ подробности   ·   F5 повторить"
            },
        })
    }
    fn stopped(reason: &str) -> Option<Self> {
        let message = match reason {
            "lab level mismatch" => "Нет нужного уровня. Проверьте вложенные папки набора.",
            "incomplete lab level" => "Для перехода на уровень нужен полный снимок.",
            "access denied" => "Нет доступа. Проверьте права на тестовый каталог.",
            "frequent tree changes" => "Частые изменения. Дождитесь окончания записи.",
            "tree membership changed"
            | "lab replaced"
            | "measurement root changed"
            | "directory membership changed"
            | "object identity changed"
            | "unexpected file identity" => "Состав папок изменился. Проверьте путь и нажмите F5.",
            "change at watch shutdown" => "Во время завершения изменились данные. Нажмите F5.",
            "watch buffer lost"
            | "watch completion failed"
            | "watch event failed"
            | "watch shutdown failed" => "Потеряно наблюдение за папками. Данные отозваны.",
            "drive changed" | "tree changed" => "Изменился диск или состав папок. Данные отозваны.",
            "excluded before open" | "unsupported attributes" => {
                "Путь содержит ссылку или неподдерживаемый объект."
            }
            "snapshot folder limit" | "lab deadline" => {
                "Превышен лимит числа папок или времени измерения."
            }
            "entry missing or enumeration failed" | "entry not found" => {
                "Не найдены контрольные папки. Проверьте тестовый набор."
            }
            "not local" | "not fixed" | "device" | "unknown volume" | "NTFS required" => {
                "Нужен локальный фиксированный том NTFS под буквой D."
            }
            _ => "Проверка не пройдена. После закрытия подробности будут в консоли.",
        };
        let mut level = Level::try_new(1, 3, 1024)?;
        for i in 0..3 {
            level.accept(level.ticket(i)?, Size::Failed);
        }
        Some(Self {
            heading: "СНИМОК ОТМЕНЁН".into(),
            data: Prepared {
                level,
                labels: vec!["—".into(); 3],
            },
            details: std::array::from_fn(|_| message.into()),
            hint: "F5 повторить   ·   Alt+F4 закрыть",
        })
    }
}

struct Report {
    snapshot: Snapshot,
    heading: String,
    by_size: Vec<OnceCell<Vec<usize>>>,
}
impl Report {
    fn new(snapshot: Snapshot) -> Option<Self> {
        let folders = snapshot.folders();
        let mut by_size = Vec::new();
        by_size.try_reserve_exact(folders.len()).ok()?;
        by_size.resize_with(folders.len(), OnceCell::new);
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let heading = format!(
            "СНИМОК  ·  {:02}.{:02}  {:02}:{:02}:{:02}",
            t.wDay, t.wMonth, t.wHour, t.wMinute, t.wSecond
        );
        Some(Self {
            snapshot,
            heading,
            by_size,
        })
    }
    fn current(&self, v: View) -> &Folder {
        &self.snapshot.folders()[v.folder.unwrap_or(0)]
    }
    // Cache only requested orderings. Folder IDs never depend on row order.
    fn order(&self, v: View) -> &[usize] {
        self.by_size[v.folder.unwrap_or(0)].get_or_init(|| {
            let children = self.current(v).children();
            let folders = self.snapshot.folders();
            let mut order: Vec<_> = (0..children.len()).collect();
            order.sort_unstable_by_key(|&slot| {
                (std::cmp::Reverse(folders[children[slot]].total()), slot)
            });
            order
        })
    }
    fn slot(&self, v: View, row: usize) -> Option<usize> {
        if v.largest_first {
            self.order(v).get(row).copied()
        } else {
            (row < self.current(v).children().len()).then_some(row)
        }
    }
    fn position(&self, v: View, slot: usize) -> usize {
        if v.largest_first {
            self.order(v).iter().position(|&i| i == slot).unwrap_or(0)
        } else {
            slot
        }
    }
    fn child(&self, v: View, row: usize) -> Option<usize> {
        self.current(v).children().get(self.slot(v, row)?).copied()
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
                    v.row = self.position(*v, row);
                }
            }
            72 => {
                // H: return to the original branch without sorting every ancestor.
                let mut ancestor = dir;
                while let Some((parent, slot)) = ancestor.parent() {
                    if parent == 0 {
                        v.folder = None;
                        v.row = self.position(*v, slot);
                        break;
                    }
                    ancestor = &self.snapshot.folders()[parent];
                }
            }
            83 => {
                let selected = self.slot(*v, v.row);
                v.largest_first = !v.largest_first;
                v.row = selected.map_or(0, |slot| self.position(*v, slot));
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
    static REPORT:RefCell<Option<Rc<Report>>>=const {RefCell::new(None)};
    static NOTICE:RefCell<Option<Rc<Notice>>>=const {RefCell::new(None)};
    static PREVIEW:Cell<Preview>=Cell::default();
    static STATE:Cell<View>=Cell::default();
    static EXAMPLES:[Option<Prepared>;4]=[&ROOT,&SUB[0],&SUB[1],&SUB[2]].map(|rows|Prepared::new(rows.iter().map(|r|r.1)));
}

#[cfg(test)]
pub(super) fn test_preview() -> Preview {
    PREVIEW.get()
}

fn color(hex: u32) -> COLORREF {
    COLORREF(hex.swap_bytes() >> 8)
}
fn scale(n: i32, dpi: i32) -> i32 {
    (n * dpi + 48) / 96
}
// Keep GDI objects only for this paint. No font or bitmap survives a DPI change.
const FONT_SIZES: [i32; 5] = [13, 14, 16, 17, 23];
struct Canvas {
    dc: HDC,
    dpi: i32,
    saved: i32,
    brush: HBRUSH,
    fonts: [OnceCell<HFONT>; FONT_SIZES.len()],
    failed: Cell<bool>,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: restore the DC before deleting our fonts. The pen and
        // brush belong to Windows and must never be deleted by the app.
        unsafe {
            let _ = RestoreDC(self.dc, self.saved);
            for font in self.fonts.iter().filter_map(OnceCell::get) {
                if !font.is_invalid() {
                    let _ = DeleteObject((*font).into());
                }
            }
        }
    }
}
impl Canvas {
    fn new(dc: HDC, dpi: i32) -> Option<Self> {
        if dc.is_invalid() || !(1..=960).contains(&dpi) {
            return None;
        }
        // SAFETY: private DC or BeginPaint DC, borrowed on the UI thread.
        // On any initialization failure Drop restores its original state.
        unsafe {
            let saved = SaveDC(dc);
            if saved == 0 {
                return None;
            }
            let brush = GetStockObject(DC_BRUSH);
            let canvas = Self {
                dc,
                dpi,
                saved,
                brush: HBRUSH(brush.0),
                fonts: Default::default(),
                failed: Cell::new(false),
            };
            if brush.is_invalid()
                || SelectObject(dc, brush).is_invalid()
                || SelectObject(dc, GetStockObject(NULL_PEN)).is_invalid()
                || SetBkMode(dc, TRANSPARENT) == 0
            {
                return None;
            }
            Some(canvas)
        }
    }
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
        if self.failed.get() || r.right <= r.left {
            return;
        }
        // SAFETY: DC_BRUSH and NULL_PEN remain selected for this frame.
        unsafe {
            if SetDCBrushColor(self.dc, color(hex)) == COLORREF(CLR_INVALID) {
                self.failed.set(true);
                return;
            }
            let d = self.px(radius * 2);
            let ok = if radius == 0 || r.right - r.left < d {
                FillRect(self.dc, &r, self.brush) != 0
            } else {
                RoundRect(self.dc, r.left, r.top, r.right, r.bottom, d, d).as_bool()
            };
            self.failed.set(!ok);
        }
    }
    fn text(&self, mut r: RECT, s: impl std::fmt::Display, hex: u32, pt: i32, right: bool) {
        if self.failed.get() {
            return;
        }
        let Some(mut label) = Label::new(s) else {
            self.failed.set(true);
            return;
        };
        if label.units().is_empty() {
            return;
        }
        let Some(slot) = FONT_SIZES.iter().position(|&n| n == pt) else {
            self.failed.set(true);
            return;
        };
        // SAFETY: DrawTextW uses the supplied count and no DT_MODIFYSTRING.
        // All selected fonts stay alive until the original DC is restored.
        unsafe {
            let font = *self.fonts[slot].get_or_init(|| {
                CreateFontW(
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
                )
            });
            if font.is_invalid()
                || SelectObject(self.dc, font.into()).is_invalid()
                || SetTextColor(self.dc, color(hex)) == COLORREF(CLR_INVALID)
                || DrawTextW(
                    self.dc,
                    label.units(),
                    &mut r,
                    DT_VCENTER
                        | DT_SINGLELINE
                        | DT_NOPREFIX
                        | DT_END_ELLIPSIS
                        | if right { DT_RIGHT } else { DT_LEFT },
                ) == 0
            {
                self.failed.set(true);
            }
        }
    }
    fn draw(&self, bounds: RECT, v: View) {
        if v.report {
            let report = REPORT.with_borrow(Clone::clone);
            let notice = NOTICE.with_borrow(Clone::clone);
            let level = notice.as_ref().map(|n| &n.data);
            self.table(bounds, v, level, report.as_deref());
        } else {
            EXAMPLES.with(|sets| {
                if let Some(data) = &sets[v.folder.map_or(0, |i| i + 1)] {
                    self.table(bounds, v, Some(data), None);
                } else {
                    self.failed.set(true);
                }
            });
        }
    }
    fn table(&self, bounds: RECT, v: View, data: Option<&Prepared>, report: Option<&Report>) {
        let notice = NOTICE.with_borrow(Clone::clone);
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
        } else if v.report {
            "FolderMeterLab"
        } else {
            v.folder.map_or("Размер папок", |i| ROOT[i].0)
        };
        self.text(rect(28, 16, 280, 40), title, fg, 23, false);
        self.text(
            rect(310, 16, 262, 40),
            report.map_or(
                if v.report {
                    notice
                        .as_ref()
                        .map_or("ПРЕДВАРИТЕЛЬНО", |n| n.heading.as_str())
                } else {
                    "ДЕМОНСТРАЦИЯ  /  01"
                },
                |r| r.heading.as_str(),
            ),
            muted,
            13,
            true,
        );
        if v.folder.is_some() {
            self.text(rect(28, 60, 85, 30), "‹  Назад", muted, 14, false);
            if let Some(report) = report {
                self.text(rect(124, 60, 104, 30), "К корню (H)", fg, 14, false);
                self.text(
                    rect(230, 60, 100, 30),
                    format_args!("Уровень {}", report.current(v).depth()),
                    muted,
                    14,
                    false,
                );
            }
        } else {
            self.text(rect(28, 60, 270, 30), "Имя", muted, 14, false);
        }
        self.text(
            rect(332, 60, 240, 30),
            if v.largest_first {
                "Размер ↓"
            } else {
                "Размер"
            },
            muted,
            14,
            true,
        );
        self.block(rect(28, 95, 544, 1), 0, line);
        let width = self.px(112) as u32;
        let first = v.row / PAGE * PAGE;
        let count = report.map_or(3, |r| r.current(v).children().len());
        if count == 0 {
            self.text(
                rect(28, 148, 544, 40),
                "Вложенных папок нет",
                muted,
                16,
                false,
            );
        }
        for offset in 0..PAGE.min(count.saturating_sub(first)) {
            let i = first + offset;
            let slot = report.and_then(|r| r.slot(v, i)).unwrap_or(i);
            let name = if let Some(r) = report {
                r.snapshot.folders()[r.current(v).children()[slot]].name()
            } else if v.report {
                NAMES[i]
            } else {
                v.folder.map_or(ROOT, |folder| SUB[folder])[i].0
            };
            let y = 104 + offset as i32 * 48;
            if i == v.row {
                self.block(rect(14, y, 572, 46), 8, selected);
                self.block(rect(14, y + 11, 3, 24), 1, fill);
            }
            self.block(rect(29, y + 14, 11, 8), 2, 0xe3a43e);
            self.block(rect(29, y + 17, 21, 14), 2, 0xf1ba48);
            self.block(rect(29, y + 20, 21, 11), 2, 0xffd675);
            self.text(rect(64, y, 276, 46), name, fg, 16, false);
            let bar = if let Some(r) = report {
                let child = r.current(v).children()[slot];
                let size = ByteSize(r.snapshot.folders()[child].total(), Language::Ru);
                self.text(rect(472, y, 100, 46), size, fg, 16, true);
                r.snapshot.child_bar(v.folder.unwrap_or(0), slot, width)
            } else if let Some(data) = data {
                let complete = matches!(data.level.size(slot), Some(Size::Complete(_)));
                let area = if complete {
                    rect(472, y, 100, 46)
                } else {
                    rect(352, y, 220, 46)
                };
                self.text(area, &data.labels[slot], fg, 16, true);
                data.level.bar(slot, width)
            } else {
                let area = rect(354, y, 218, 46);
                match PREVIEW.get().rows[i] {
                    Size::Complete(n) => {
                        self.text(area, ByteSize(n, Language::Ru), muted, 16, true)
                    }
                    status => self.text(
                        area,
                        match status {
                            Size::Partial(_) => "Пропуски",
                            Size::Limited => "Лимит",
                            Size::Denied => "Нет доступа",
                            _ => "Подсчёт…",
                        },
                        muted,
                        16,
                        true,
                    ),
                }
                continue;
            };
            let mut r = rect(352, y + 20, 112, 6);
            r.right = r.left + width as i32;
            if let Some(bar) = bar {
                if bar.approximate {
                    self.text(rect(323, y, 26, 46), "≈", muted, 17, true);
                }
                self.block(r, 3, track);
                r.right = r.left + bar.pixels as i32;
                self.block(r, 3, fill);
            }
        }
        self.block(rect(28, 258, 544, 1), 0, line);
        let details = rect(28, 269, 544, 28);
        let hint = rect(28, 296, 544, 26);
        if let Some(n) = notice {
            self.text(details, &n.details[v.row], muted, 14, false);
            self.text(hint, n.hint, muted, 14, false);
        } else if report.is_none() && data.is_none() {
            let preview = PREVIEW.get();
            if preview.visited != 0 {
                self.text(
                    details,
                    format_args!(
                        "Обработано записей   ·   {}     Данные предварительные",
                        preview.visited
                    ),
                    muted,
                    14,
                    false,
                );
            } else {
                self.text(
                    details,
                    if preview.slow_start {
                        "Проверка папок занимает больше времени. Можно отменить."
                    } else if preview.attempt > 1 {
                        "Дерево изменилось. Повторная проверка…"
                    } else {
                        "Проверка размеров. Пока видны предварительные данные."
                    },
                    muted,
                    14,
                    false,
                );
            }
            self.text(hint, "Esc отменить     ·     T тема", muted, 14, false);
        } else if let Some(r) = report {
            let folder = r.current(v);
            if let Some(id) = r.child(v, v.row) {
                let selected = &r.snapshot.folders()[id];
                let line = format_args!(
                    "{} из {}  ·  {} Б  ·  Файлов {}",
                    v.row + 1,
                    folder.children().len(),
                    selected.total(),
                    selected.files()
                );
                if v.folder.is_some() {
                    self.text(
                        details,
                        format_args!(
                            "{line}  ·  Здесь {}",
                            ByteSize(folder.direct(), Language::Ru)
                        ),
                        muted,
                        14,
                        false,
                    );
                } else {
                    self.text(details, line, muted, 14, false);
                }
            } else {
                self.text(
                    details,
                    format_args!(
                        "В этой папке  ·  {} Б  ·  Файлов {}",
                        folder.direct(),
                        folder.files()
                    ),
                    muted,
                    14,
                    false,
                );
            }
            self.text(
                hint,
                if folder.hard_links() > 0 {
                    "Жёсткие ссылки учтены по именам  ·  F5 обновить"
                } else {
                    "Enter открыть   ·   Backspace назад   ·   S размер   ·   F5 обновить"
                },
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

// Limit the transient bitmap to one million 32-bit pixels. At larger
// scales draw straight into the paint DC without a second full-size surface.
fn can_buffer(bounds: RECT) -> bool {
    bounds.right > 0
        && bounds.bottom > 0
        && i64::from(bounds.right) * i64::from(bounds.bottom) <= 1024 * 1024
}
fn render(dc: HDC, bounds: RECT, dpi: i32, view: View) -> bool {
    let Some(canvas) = Canvas::new(dc, dpi) else {
        return false;
    };
    canvas.draw(bounds, view);
    !canvas.failed.get()
}

fn present(dc: HDC, bounds: RECT, dpi: i32, view: View, copy: impl FnOnce(HDC) -> bool) {
    // SAFETY: only private objects are selected into the temporary DC.
    // Always release it before deleting the bitmap or retrying without it.
    unsafe {
        if can_buffer(bounds) {
            let buffer = CreateCompatibleDC(Some(dc));
            if !buffer.is_invalid() {
                let bitmap = CreateCompatibleBitmap(dc, bounds.right, bounds.bottom);
                let shown = !bitmap.is_invalid()
                    && !SelectObject(buffer, bitmap.into()).is_invalid()
                    && render(buffer, bounds, dpi, view)
                    && copy(buffer);
                let _ = DeleteDC(buffer);
                if !bitmap.is_invalid() {
                    let _ = DeleteObject(bitmap.into());
                }
                if shown {
                    return;
                }
            }
        }
        // A failed copy must not leave the previous numbers on the screen.
        if !render(dc, bounds, dpi, view) {
            FillRect(dc, &bounds, HBRUSH(GetStockObject(BLACK_BRUSH).0));
        }
    }
}

fn paint(h: HWND) {
    // SAFETY: both DCs stay live through BitBlt. Every BeginPaint is paired.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        if !dc.is_invalid() {
            let mut r = RECT::default();
            if GetClientRect(h, &mut r).is_ok() && r.right > 0 && r.bottom > 0 {
                present(dc, r, GetDpiForWindow(h) as i32, STATE.get(), |buffer| {
                    BitBlt(dc, 0, 0, r.right, r.bottom, Some(buffer), 0, 0, SRCCOPY).is_ok()
                });
            } else {
                FillRect(dc, &ps.rcPaint, HBRUSH(GetStockObject(BLACK_BRUSH).0));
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
        WM_KEYDOWN => {
            if w.0 == 83 && l.0 & (1 << 30) != 0 {
                return LRESULT(0);
            }
            key = w.0;
        }
        WM_MOUSEWHEEL if v.report => key = if (w.0 >> 16) as i16 > 0 { 38 } else { 40 },
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let dpi = unsafe { GetDpiForWindow(h) }.max(1) as i32;
            let x = (l.0 as i16 as i32) * 96 / dpi;
            let y = ((l.0 >> 16) as i16 as i32) * 96 / dpi;
            if (104..248).contains(&y) {
                let row = v.row / PAGE * PAGE + ((y - 104) / 48) as usize;
                if v.report
                    && !NOTICE.with_borrow(Option::is_some)
                    && !REPORT
                        .with_borrow(|r| r.as_ref().is_some_and(|r| r.child(v, row).is_some()))
                {
                    return LRESULT(0);
                }
                v.row = row;
                if msg == WM_LBUTTONDBLCLK {
                    key = 13;
                }
            } else if (60..90).contains(&y)
                && (124..228).contains(&x)
                && v.report
                && v.folder.is_some()
            {
                key = 72;
            } else if (60..90).contains(&y)
                && (332..572).contains(&x)
                && v.report
                && msg == WM_LBUTTONDOWN
            {
                key = 83;
            } else if (60..90).contains(&y) && x < 124 {
                key = 8;
            }
        }
        _ => return unsafe { DefWindowProcW(h, msg, w, l) },
    }
    if v.report && key != 84 {
        REPORT.with_borrow(|r| {
            if let Some(r) = r.as_ref() {
                r.input(&mut v, key);
            } else if NOTICE.with_borrow(Option::is_some) {
                match key {
                    38 => v.row = v.row.saturating_sub(1),
                    40 => v.row = (v.row + 1).min(2),
                    _ => {}
                }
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

// A private auto-reset event wakes the UI without polling the disk or a
// timer. The worker holds its own reference, never a borrowed window handle.
struct Active {
    event: Arc<OwnedHandle>,
    job: Job,
}

impl Active {
    fn start(scan: Scan, schedule: Schedule) -> Result<Self> {
        // SAFETY: transfer ownership of a new, unnamed event once.
        let event = Arc::new(unsafe {
            OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0)
        });
        let wake = Arc::clone(&event);
        let job = Job::start(scan, schedule, move || {
            // SAFETY: the Arc keeps the event live through the call.
            unsafe {
                let _ = SetEvent(HANDLE(wake.as_raw_handle()));
            }
        })
        .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
        Ok(Self { event, job })
    }
    fn wait(&self) -> Result<()> {
        let handle = HANDLE(self.event.as_raw_handle());
        // Round up to avoid polling during the last fraction of a millisecond.
        let remaining = self.job.next_wait().as_nanos().div_ceil(1_000_000) as u32;
        // SAFETY: self owns the event, and this thread services the UI.
        let state = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[handle]),
                remaining,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if state == WAIT_FAILED {
            return Err(windows::core::Error::from_thread());
        }
        Ok(())
    }
}

// Keep only a fixed lab key and sort direction for one F5. Never keep
// the previous tree, row number, node IDs or measured values in the hint.
struct Focus {
    selected: Selection,
    largest_first: bool,
}

impl Focus {
    fn remember(report: &Report, level: LabLevel, view: View) -> Option<Self> {
        // Avoid building an unrelated folder's sort order just to leave it.
        let current = report.current(view);
        if current.depth() != u32::from(level.depth()) || current.children().len() != NAMES.len() {
            return None;
        }
        let selected = Selection::remember(
            level,
            &report.snapshot,
            view.folder.unwrap_or(0),
            report.child(view, view.row)?,
        )?;
        Some(Self {
            selected,
            largest_first: view.largest_first,
        })
    }

    fn restore(self, report: &Report, level: LabLevel, view: &mut View) {
        if let Some(slot) = self
            .selected
            .restore(level, &report.snapshot, view.folder.unwrap_or(0))
        {
            view.largest_first = self.largest_first;
            view.row = report.position(*view, slot);
        }
    }
}

fn begin_refresh(level: LabLevel) -> (Schedule, Option<Focus>) {
    let next = REPORT.with_borrow(|report| {
        let schedule = report
            .as_ref()
            .filter(|_| level == LabLevel::ROOT)
            .map(|report| report.snapshot.refresh_schedule())
            .unwrap_or_default();
        let focus = report
            .as_ref()
            .and_then(|r| Focus::remember(r, level, STATE.get()));
        (schedule, focus)
    });
    reset_view();
    next
}

fn reset_view() {
    REPORT.with_borrow_mut(|r| *r = None);
    NOTICE.with_borrow_mut(|n| *n = None);
    PREVIEW.set(Preview::default());
    STATE.set(View {
        report: true,
        light: STATE.get().light,
        ..View::default()
    });
}

pub fn run(report: Option<(Scan, LabLevel)>) -> Result<()> {
    if report.is_some() {
        reset_view();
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
        let _ = UpdateWindow(h);
        message_loop(h, report)
    }
}

// A preview or incomplete summary describes the root. Never reuse its
// numbers for identically named children of the requested nested view.
fn select_start(update: Update, level: LabLevel) -> (Update, Option<usize>) {
    if level == LabLevel::ROOT {
        return (update, None);
    }
    match update {
        Update::Ready(snapshot) => match level.resolve(&snapshot) {
            Ok((parent, _)) => (Update::Ready(snapshot), Some(parent)),
            Err(reason) => (Update::Stopped(reason), None),
        },
        Update::Waiting(mut preview) => {
            preview.rows.fill(Size::Pending);
            (Update::Waiting(preview), None)
        }
        Update::Summary(_) => (Update::Stopped("incomplete lab level"), None),
        other => (other, None),
    }
}

fn message_loop(h: HWND, report: Option<(Scan, LabLevel)>) -> Result<()> {
    pump(h, report, |_| false)
}

pub(super) fn pump(
    h: HWND,
    report: Option<(Scan, LabLevel)>,
    mut handled: impl FnMut(&MSG) -> bool,
) -> Result<()> {
    // SAFETY: this thread created h. Workers use only an unnamed event.
    unsafe {
        let mut msg = MSG::default();
        let level = report.map_or(LabLevel::ROOT, |(_, level)| level);
        let mut active = report
            .map(|(scan, _)| Active::start(scan, Schedule::default()))
            .transpose()?;
        let mut stopped = None;
        let mut focus: Option<Focus> = None;
        loop {
            let was_busy = active.is_some();
            if let Some(work) = &mut active {
                work.wait()?;
                match work.job.poll().map(|u| select_start(u, level)) {
                    Ok((Update::Idle, _)) => {}
                    Ok((Update::Waiting(progress), _)) => {
                        PREVIEW.set(progress);
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                    Ok((Update::Ready(snapshot), folder)) => {
                        let next = Report::new(snapshot)
                            .ok_or_else(|| windows::core::Error::from_hresult(E_OUTOFMEMORY))?;
                        let mut view = View {
                            folder,
                            row: 0,
                            ..STATE.get()
                        };
                        if let Some(hint) = focus.take() {
                            hint.restore(&next, level, &mut view);
                        }
                        STATE.set(view);
                        REPORT.with_borrow_mut(|r| *r = Some(Rc::new(next)));
                        active = None;
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                    Ok((update @ (Update::Summary(_) | Update::Stopped(_)), _)) => {
                        // A completed worker can be retried manually. A timeout
                        // or broken channel below must instead end this process.
                        focus = None;
                        reset_view();
                        let notice = match update {
                            Update::Summary(rows) => Notice::summary(rows),
                            Update::Stopped(reason) => {
                                stopped = Some(reason);
                                Notice::stopped(reason)
                            }
                            _ => None,
                        }
                        .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
                        NOTICE.with_borrow_mut(|n| *n = Some(Rc::new(notice)));
                        active = None;
                        let _ = InvalidateRect(Some(h), None, false);
                    }
                    Err(reason) => {
                        let _ = DestroyWindow(h);
                        eprintln!("STOP: {reason}");
                        return Err(windows::core::Error::from_hresult(E_FAIL));
                    }
                }
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    continue;
                }
                if msg.message == WM_QUIT {
                    break;
                }
            } else {
                match GetMessageW(&mut msg, None, 0, 0).0 {
                    -1 => return Err(windows::core::Error::from_thread()),
                    0 => break,
                    _ => {}
                }
            }
            // The test observer must see messages dequeued by this very loop.
            if handled(&msg) {
                continue;
            }
            if msg.hwnd == h && msg.message == WM_KEYDOWN {
                if was_busy && msg.wParam.0 == 27 {
                    let _ = DestroyWindow(h);
                    return Ok(());
                }
                if let Some((scan, _)) = report
                    && msg.wParam.0 == 116
                    && msg.lParam.0 & (1 << 30) == 0
                    && !was_busy
                {
                    stopped = None;
                    let (schedule, hint) = begin_refresh(level);
                    focus = hint;
                    let _ = InvalidateRect(Some(h), None, false);
                    let _ = UpdateWindow(h);
                    active = Some(Active::start(scan, schedule)?);
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Never block a visible UI on a redirected console. Preserve a
        // failure exit code unless the user requested a fresh scan.
        if let Some(reason) = stopped {
            eprintln!("STOP: {reason}");
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "demo/tests.rs"]
mod tests;
