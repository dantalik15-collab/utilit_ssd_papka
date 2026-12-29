//! One immutable, premultiplied BGRA surface. The DC never reads the screen.
use crate::common::Check;
use folder_meter::{
    Language, Level, Size, format_bytes,
    overlay::{Frame, Plan},
};
use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::w,
};

struct Canvas {
    dc: HDC,
    font: HFONT,
    bitmap: HBITMAP,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the private DC is the only one selecting these objects.
        unsafe {
            let _ = DeleteDC(self.dc);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
        }
    }
}

// Coverage from monochrome antialiased glyphs on black. Windows expects
// premultiplied color channels (never greater than the alpha channel).
fn tint(rgb: u32, alpha: u32) -> u32 {
    let channel = |shift: u32| (((rgb >> shift) & 255) * alpha + 127) / 255;
    (alpha << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn paint(
    frame: &Frame,
    light: bool,
    submit: impl FnOnce(HDC, Plan, &[u32]) -> Check<()>,
) -> Check<()> {
    if !(96..=480).contains(&frame.dpi) {
        return Err("DPI");
    }
    let sizes = [8u128 << 30, 2 << 30, 0];
    let mut labels = sizes.map(|n| {
        format!("Тест {}", format_bytes(n, Language::Ru))
            .encode_utf16()
            .collect::<Vec<_>>()
    });
    let mut level = Level::try_new(1, 3, 1024).ok_or("lab level")?;
    for (i, n) in sizes.into_iter().enumerate() {
        if !level.accept(level.ticket(i).ok_or("lab row")?, Size::Complete(n)) {
            return Err("lab sizes");
        }
    }
    let (fill, track, text) = if light {
        (0x993f55, 0xf0dfe3, 0x231f23)
    } else {
        (0xce7485, 0x49343b, 0xf9f7f8)
    };
    // SAFETY: all objects live on this thread. Measurements and drawing use
    // the same selected font. No native buffer outlives the canvas.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err("memory DC");
        }
        let mut canvas = Canvas {
            dc,
            font: HFONT::default(),
            bitmap: HBITMAP::default(),
        };
        canvas.font = CreateFontW(
            -((frame.dpi as i32 * 9 + 36) / 72),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        if canvas.font.is_invalid() || SelectObject(dc, canvas.font.into()).is_invalid() {
            return Err("font");
        }
        let mut extent = SIZE::default();
        for label in &labels {
            let mut s = SIZE::default();
            if !GetTextExtentPoint32W(dc, label, &mut s).as_bool() || s.cx <= 0 || s.cy <= 0 {
                return Err("measure text");
            }
            extent.cx = extent.cx.max(s.cx);
            extent.cy = extent.cy.max(s.cy);
        }
        let p = frame.plan(extent.cx, extent.cy)?;
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = p.width;
        info.bmiHeader.biHeight = -p.height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut ptr = std::ptr::null_mut();
        canvas.bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut ptr, None, 0)
            .map_err(|_| "bitmap")?;
        if ptr.is_null() || SelectObject(dc, canvas.bitmap.into()).is_invalid() {
            return Err("select bitmap");
        }
        // 32bpp BI_RGB has no row padding. Plan bounds this to 1 MiB.
        let len = (p.width * p.height) as usize;
        std::ptr::write_bytes(ptr.cast::<u32>(), 0, len);
        if SetTextColor(dc, COLORREF(0xffffff)) == COLORREF(CLR_INVALID)
            || SetBkMode(dc, TRANSPARENT) == 0
        {
            return Err("text style");
        }
        for (c, label) in frame.cells.iter().zip(&mut labels) {
            let mut r = RECT {
                left: p.width - p.padding - extent.cx,
                top: c.top - p.strip.top,
                right: p.width - p.padding,
                bottom: c.bottom - p.strip.top,
            };
            if DrawTextW(
                dc,
                label,
                &mut r,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            ) == 0
            {
                return Err("label");
            }
        }
        if !GdiFlush().as_bool() {
            return Err("GDI flush");
        }
        // No GDI access while the slice is borrowed.
        let pixels = std::slice::from_raw_parts_mut(ptr.cast::<u32>(), len);
        for color in pixels.iter_mut() {
            *color = tint(text, *color & 255);
        }
        if p.track > 0 {
            for (i, c) in frame.cells.iter().enumerate() {
                let n = level.bar(i, p.track as u32).ok_or("lab bar")?.pixels as i32;
                let top = c.top - p.strip.top + (c.bottom - c.top - p.thickness) / 2;
                for y in 0..p.thickness {
                    for x in 0..p.track {
                        let dx = (p.thickness - 1 - 2 * x.min(p.track - 1 - x)).max(0);
                        let dy = 2 * y + 1 - p.thickness;
                        let edge =
                            ((p.thickness + 1) as f32 - ((dx * dx + dy * dy) as f32).sqrt()) * 0.5;
                        let alpha = (255.0 * edge.clamp(0.0, 1.0)).round() as u32;
                        let index = ((top + y) * p.width + p.padding + x) as usize;
                        pixels[index] = tint(if x < n { fill } else { track }, alpha);
                    }
                }
            }
        }
        submit(dc, p, pixels)
    }
}

pub fn prepare(window: HWND, frame: &Frame, light: bool) -> Check<folder_meter::binding::Bounds> {
    let mut strip = folder_meter::binding::Bounds::default();
    paint(frame, light, |dc, p, _| {
        strip = p.strip;
        let dest = POINT {
            x: p.strip.left,
            y: p.strip.top,
        };
        let size = SIZE {
            cx: p.width,
            cy: p.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: copy synchronously into our own still-hidden window.
        unsafe {
            UpdateLayeredWindow(
                window,
                None,
                Some(&dest),
                Some(&size),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|_| "layer update")
    })?;
    Ok(strip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_meter::binding::Bounds;
    #[test]
    fn memory_layer_has_clear_margins_and_three_proportions() {
        let area = Bounds {
            left: 0,
            top: 0,
            right: 300,
            bottom: 120,
        };
        let f = Frame {
            window: 1,
            pid: 1,
            born: 1,
            view: 2,
            rect: area,
            viewport: area,
            dpi: 96,
            cells: [0, 40, 80].map(|top| Bounds {
                top,
                bottom: top + 40,
                ..area
            }),
        };
        for light in [true, false] {
            paint(&f, light, |_, p, pixels| {
                let color = |x: i32, y: i32| pixels[(y * p.width + x) as usize];
                assert!(
                    pixels
                        .iter()
                        .all(|v| [0, 8, 16].iter().all(|shift| (v >> shift) & 255 <= v >> 24))
                );
                assert_eq!(color(0, 0), 0);
                assert_eq!(p.track, 112);
                let (fill, bg) = if light {
                    (0xff993f55, 0xfff0dfe3)
                } else {
                    (0xffce7485, 0xff49343b)
                };
                for (y, n) in [(20, 90i32), (60, 22), (100, 0)] {
                    assert_eq!(color(4 + n.max(1), y), bg);
                    if n > 0 {
                        assert_eq!(color(3 + n, y), fill);
                    }
                    assert!((180..296).any(|x| (y - 8..y + 8).any(|v| color(x, v) != 0)));
                }
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn native_binding_to_pixels_is_independent_of_sort_and_provider_order() {
        use folder_meter::binding::{Header, Layout, NAMES, Row, Shell, confirm};
        use std::time::Duration;
        const ORDERS: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let area = Bounds {
            left: -600,
            top: -40,
            right: 0,
            bottom: 120,
        };
        for physical in ORDERS {
            let mut origins = [(0, 0); 3];
            let mut slots = Vec::new();
            for (position, id) in physical.into_iter().enumerate() {
                let top = 40 * position as i32;
                origins[id] = (-580, top + 5);
                let rect = Bounds {
                    top,
                    bottom: top + 40,
                    ..area
                };
                slots.push(Row {
                    name: NAMES[id].into(),
                    rect,
                    sizes: vec![(Bounds { left: -300, ..rect }, true)],
                });
            }
            let shell = Shell {
                view: 2,
                bounds: area,
                columns: 2,
                size_column: 1,
                origins,
            };
            for provider in ORDERS {
                let layout = Layout {
                    headers: vec![
                        Header {
                            rect: Bounds {
                                bottom: 0,
                                right: -300,
                                ..area
                            },
                            size_label: false,
                        },
                        Header {
                            rect: Bounds {
                                bottom: 0,
                                left: -300,
                                ..area
                            },
                            size_label: true,
                        },
                    ],
                    rows: provider.map(|i| slots[i].clone()).into(),
                };
                let cells = confirm(&shell, &shell, &layout, &layout, Duration::ZERO).unwrap();
                let frame = Frame {
                    window: 1,
                    pid: 1,
                    born: 1,
                    view: 2,
                    rect: area,
                    viewport: area,
                    dpi: 96,
                    cells,
                };
                for light in [false, true] {
                    paint(&frame, light, |_, p, px| {
                        let fill = if light { 0xff993f55 } else { 0xffce7485 };
                        let track = if light { 0xfff0dfe3 } else { 0xff49343b };
                        for (row, id) in physical.into_iter().enumerate() {
                            let start = (40 * row + 20) * p.width as usize + p.padding as usize;
                            // Independent expectations for 8 / 2 / 0 GiB at 112 px.
                            for x in 3..109 {
                                assert_eq!(
                                    px[start + x],
                                    if x < [90, 22, 0][id] { fill } else { track }
                                );
                            }
                        }
                        Ok(())
                    })
                    .unwrap();
                }
            }
        }
        println!("LAB_BINDING rendered=72 rows=216");
    }
}
