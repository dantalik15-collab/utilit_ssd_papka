//! Only fixed, clearly labelled test values can reach an Explorer popup.
use crate::common::Check;
use folder_meter::overlay::{Frame, Plan};
use windows::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[path = "raster.rs"]
mod raster;

fn paint(
    frame: &Frame,
    light: bool,
    submit: impl FnOnce(HDC, Plan, &[u32]) -> Check<()>,
) -> Check<()> {
    raster::paint(
        frame,
        light,
        folder_meter::lab::IndicatorSource::Example(frame.level),
        submit,
    )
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
            level: folder_meter::lab::LabLevel::ROOT,
            window: 1,
            pid: 1,
            born: 1,
            view: 2,
            rect: area,
            viewport: area,
            row_spans: [(0, 40), (40, 80), (80, 120)],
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
        use folder_meter::binding::{
            Header, Layout, NAMES, Row, RuntimeId, Shell, SizeCell, confirm,
        };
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
                    id: RuntimeId::new(&[2, id as i32]).unwrap(),
                    name: NAMES[id].into(),
                    rect,
                    sizes: vec![SizeCell {
                        id: RuntimeId::new(&[3, id as i32]).unwrap(),
                        rect: Bounds { left: -300, ..rect },
                        empty: true,
                    }],
                });
            }
            let mut shell = Shell {
                level: folder_meter::lab::LabLevel::ROOT,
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
                            id: RuntimeId::new(&[1, 0]).unwrap(),
                            rect: Bounds {
                                bottom: 0,
                                right: -300,
                                ..area
                            },
                            size_label: false,
                        },
                        Header {
                            id: RuntimeId::new(&[1, 1]).unwrap(),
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
                for (depth, expected) in [
                    (0, [90, 22, 0]),
                    (1, [0, 56, 56]),
                    (2, [56, 56, 0]),
                    (20, [56, 56, 0]),
                ] {
                    shell.level = folder_meter::lab::LabLevel::new(depth).unwrap();
                    let cells = confirm(&shell, &shell, &layout, &layout, Duration::ZERO).unwrap();
                    let frame = Frame {
                        level: shell.level,
                        window: 1,
                        pid: 1,
                        born: 1,
                        view: 2,
                        rect: area,
                        viewport: area,
                        row_spans: layout.row_spans().unwrap(),
                        dpi: 96,
                        cells,
                    };
                    for light in [false, true] {
                        paint(&frame, light, |_, p, px| {
                            let fill = if light { 0xff993f55 } else { 0xffce7485 };
                            let track = if light { 0xfff0dfe3 } else { 0xff49343b };
                            for (row, id) in physical.into_iter().enumerate() {
                                let start = (40 * row + 20) * p.width as usize + p.padding as usize;
                                // Independent per-level expectations for a 112 px track.
                                for x in 3..109 {
                                    assert_eq!(
                                        px[start + x],
                                        if x < expected[id] { fill } else { track }
                                    );
                                }
                            }
                            Ok(())
                        })
                        .unwrap();
                    }
                }
            }
        }
        println!("LAB_BINDING levels=4 rendered=288 rows=864");
    }
}
