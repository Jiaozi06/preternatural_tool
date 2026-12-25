//! Direct2D draws straight into a premultiplied bitmap. GDI only supplies the
//! memory DC required by UpdateLayeredWindow, including the translucent corners.
use super::{wide, Order, HEADING, ROW, SWITCH_W, SWITCH_X, WIDTH};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut, NonNull};
use winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM;
use winapi::shared::windef::RECT;
use winapi::um::{
    d2d1::*,
    dcommon::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, DWRITE_MEASURING_MODE_NATURAL},
    dwrite::*,
    unknwnbase::IUnknown,
};
use winapi::Interface;
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Appearance {
    pub items: usize,
    pub order: Order,
    pub bound: usize,
    pub mask: usize,
    pub cooldown: usize,
    pub switches: bool,
    pub opacity: u8,
}

fn check(hr: i32) -> io::Result<()> {
    if hr < 0 {
        Err(io::Error::other(format!(
            "Direct2D / DirectWrite HRESULT 0x{hr:08X}"
        )))
    } else {
        Ok(())
    }
}

// Own exactly one reference returned by the native factory.
struct Com<T: Interface>(NonNull<T>);

impl<T: Interface> Com<T> {
    unsafe fn create(make: impl FnOnce(*mut *mut T) -> i32) -> io::Result<Self> {
        let mut object = null_mut();
        check(make(&mut object))?;
        NonNull::new(object)
            .map(Self)
            .ok_or_else(|| io::Error::other("空 COM 对象"))
    }
}

impl<T: Interface> std::ops::Deref for Com<T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { self.0.as_ref() }
    }
}

impl<T: Interface> Drop for Com<T> {
    fn drop(&mut self) {
        unsafe {
            self.0.cast::<IUnknown>().as_ref().Release();
        }
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    size: SIZE,
    #[cfg(test)]
    bits: *mut u8,
}

impl Surface {
    fn new(dpi: u32, height: i32) -> io::Result<Self> {
        let size = SIZE {
            cx: super::pixels(WIDTH, dpi),
            cy: super::pixels(height, dpi),
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                let err = io::Error::last_os_error();
                DeleteDC(dc);
                return Err(err);
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() {
                let err = io::Error::last_os_error();
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err(err);
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
                size,
                #[cfg(test)]
                bits: bits.cast(),
            })
        }
    }

    fn present(&self, window: HWND, opacity: u8) -> io::Result<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        if unsafe {
            UpdateLayeredWindow(
                window,
                null_mut(),
                null(),
                &self.size,
                self.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

pub(super) struct Renderer {
    pub dpi: u32,
    pub height: i32,
    target: Com<ID2D1DCRenderTarget>,
    brush: Com<ID2D1SolidColorBrush>,
    label: Com<IDWriteTextFormat>,
    caption: Com<IDWriteTextFormat>,
    surface: Surface,
    last: Option<Appearance>,
}

type Color = D2D1_COLOR_F;
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.,
        g: g as f32 / 255.,
        b: b as f32 / 255.,
        a: 1.,
    }
}
const MUTED: Color = rgb(165, 181, 201);
const ACCENT: Color = rgb(101, 225, 196);

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D1_RECT_F {
    D2D1_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

impl Renderer {
    pub fn new(dpi: u32, height: i32) -> io::Result<Self> {
        let surface = Surface::new(dpi, height)?;
        unsafe {
            let factory = Com::<ID2D1Factory>::create(|out| {
                D2D1CreateFactory(
                    D2D1_FACTORY_TYPE_SINGLE_THREADED,
                    &ID2D1Factory::uuidof(),
                    null(),
                    out.cast(),
                )
            })?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                _type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = Com::create(|out| factory.CreateDCRenderTarget(&props, out))?;
            let bounds = RECT {
                left: 0,
                top: 0,
                right: surface.size.cx,
                bottom: surface.size.cy,
            };
            check(target.BindDC(surface.dc.cast(), &bounds))?;
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = Com::create(|out| target.CreateSolidColorBrush(&MUTED, null(), out))?;
            let write = Com::<IDWriteFactory>::create(|out| {
                DWriteCreateFactory(
                    DWRITE_FACTORY_TYPE_SHARED,
                    &IDWriteFactory::uuidof(),
                    out.cast(),
                )
            })?;
            let format = |size: f32, align| -> io::Result<Com<IDWriteTextFormat>> {
                let font = Com::create(|out| {
                    write.CreateTextFormat(
                        wide("Microsoft YaHei UI").as_ptr(),
                        null_mut(),
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        wide("zh-CN").as_ptr(),
                        out,
                    )
                })?;
                check(font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP))?;
                check(font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER))?;
                check(font.SetTextAlignment(align))?;
                Ok(font)
            };
            Ok(Self {
                dpi,
                height,
                target,
                brush,
                surface,
                last: None,
                label: format(16., DWRITE_TEXT_ALIGNMENT_LEADING)?,
                caption: format(14., DWRITE_TEXT_ALIGNMENT_CENTER)?,
            })
        }
    }

    pub fn update(&mut self, window: HWND, view: Appearance) -> io::Result<()> {
        if self.last != Some(view) {
            self.draw(view)?;
            self.surface.present(window, view.opacity)?;
            self.last = Some(view);
        }
        Ok(())
    }

    fn color(&self, color: Color) -> *mut ID2D1Brush {
        unsafe {
            self.brush.SetColor(&color);
        }
        self.brush.0.as_ptr().cast()
    }

    fn rounded(&self, rect: D2D1_RECT_F, radius: f32, color: Color) {
        let shape = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.target.FillRoundedRectangle(&shape, self.color(color));
        }
    }

    fn circle(&self, x: f32, y: f32, radius: f32, color: Color) {
        let shape = D2D1_ELLIPSE {
            point: D2D1_POINT_2F { x, y },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.target.FillEllipse(&shape, self.color(color));
        }
    }

    fn text(&self, text: &str, y: f32, right: bool, color: Color) {
        let text = wide(text);
        let center = (SWITCH_X + SWITCH_W / 2) as f32;
        let (font, bounds) = if right {
            (
                &self.caption,
                rect(center - 27., y - 13., center + 27., y + 13.),
            )
        } else {
            (&self.label, rect(32., y - 13., SWITCH_X as f32, y + 13.))
        };
        unsafe {
            self.target.DrawText(
                text.as_ptr(),
                (text.len() - 1) as _,
                font.0.as_ptr(),
                &bounds,
                self.color(color),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
    fn draw(&self, view: Appearance) -> io::Result<()> {
        let w = WIDTH as f32;
        let h = self.height as f32;
        unsafe {
            self.target.BeginDraw();
            self.target.Clear(null());
        }
        self.rounded(rect(0., 0., w, h), 14., rgb(63, 77, 96));
        self.rounded(rect(1., 1., w - 1., h - 1.), 13., rgb(23, 30, 42));
        for x in [15., 21.] {
            for y in [13., 19., 25.] {
                self.circle(x, y, 1.6, MUTED);
            }
        }
        self.text("功能状态", 19., false, rgb(228, 236, 247));
        self.text(
            if view.switches { "开关" } else { "状态" },
            19.,
            true,
            MUTED,
        );
        let divider = HEADING as f32 - 3.;
        unsafe {
            self.target.FillRectangle(
                &rect(14., divider, w - 14., divider + 1.),
                self.color(rgb(49, 62, 80)),
            );
        }
        for (i, (label, bit)) in view.order.rows(view.items).enumerate() {
            let cy = (HEADING + ROW * i as i32 + ROW / 2) as f32;
            let bound = view.bound & bit != 0;
            let on = view.mask & bit != 0;
            let cooling = on && view.cooldown & bit != 0;
            let (color, status) = if !bound {
                (MUTED, "未绑定")
            } else if cooling {
                (rgb(255, 174, 66), "冷却")
            } else if on {
                (rgb(56, 214, 142), "开启")
            } else {
                (rgb(246, 100, 102), "关闭")
            };
            self.circle(18., cy, 4., color);
            self.text(
                label,
                cy,
                false,
                if bound { rgb(239, 244, 250) } else { MUTED },
            );
            if !bound || !view.switches {
                self.text(status, cy, true, color);
                continue;
            }
            let x = SWITCH_X as f32;
            let end = x + SWITCH_W as f32;
            let track = if on { ACCENT } else { rgb(75, 88, 108) };
            self.rounded(rect(x, cy - 9., end, cy + 9.), 9., track);
            let knob = if on {
                rgb(12, 42, 37)
            } else {
                rgb(232, 238, 246)
            };
            self.circle(if on { end - 9. } else { x + 9. }, cy, 6., knob);
        }
        unsafe { check(self.target.EndDraw(null_mut(), null_mut())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macros::{
        GUN_ENABLED, PICKUP_ENABLED, QUICK_ENABLED, SIDE_ENABLED, WHIP_SWITCH_ENABLED,
    };

    fn capture(renderer: &Renderer) -> image::RgbaImage {
        let surface = &renderer.surface;
        let (w, h) = (surface.size.cx as u32, surface.size.cy as u32);
        unsafe {
            GdiFlush();
        }
        image::RgbaImage::from_fn(w, h, |x, y| {
            let [b, g, r, a] = unsafe {
                surface
                    .bits
                    .cast::<[u8; 4]>()
                    .add((y * w + x) as usize)
                    .read()
            };
            let straight = |c: u8| ((u32::from(c) * 255) / u32::from(a.max(1))).min(255) as u8;
            image::Rgba([straight(r), straight(g), straight(b), a])
        })
    }

    #[test]
    fn filtered_panel_shrinks_and_preserves_status_colors() {
        let items = PICKUP_ENABLED | WHIP_SWITCH_ENABLED | QUICK_ENABLED | SIDE_ENABLED;
        let view = Appearance {
            items,
            order: Order::default(),
            bound: items,
            mask: items & !SIDE_ENABLED,
            cooldown: WHIP_SWITCH_ENABLED,
            switches: true,
            opacity: 255,
        };
        let renderer = Renderer::new(96, super::super::panel_height(items)).unwrap();
        renderer.draw(view).unwrap();
        let frame = capture(&renderer);
        assert_eq!(frame.height(), (HEADING + 4 * ROW + 8) as u32);
        let dot = |i| frame.get_pixel(18, (HEADING + i * ROW + ROW / 2) as u32);
        assert!(dot(0)[1] > dot(0)[0]);
        assert!(dot(1)[0] > dot(1)[1] && dot(1)[1] > 150);
        assert!(dot(2)[1] > dot(2)[0]);
        assert!(dot(3)[0] > dot(3)[1] && dot(3)[1] < 150);
        let mut sorted = view;
        sorted.order.move_to(9, 0);
        sorted.order.move_to(9, 0);
        renderer.draw(sorted).unwrap();
        let reordered = capture(&renderer);
        assert_eq!(
            reordered.get_pixel(18, (HEADING + ROW + ROW / 2) as u32),
            dot(3)
        );
        assert_eq!(
            reordered.get_pixel(18, (HEADING + 3 * ROW + ROW / 2) as u32),
            dot(1)
        );
        if let Some(path) = std::env::var_os("LVWAN_OVERLAY_PREVIEW") {
            reordered
                .save(std::path::Path::new(&path).join("overlay-sorted.png"))
                .unwrap();
            frame
                .save(std::path::Path::new(&path).join("overlay-layout.png"))
                .unwrap();
        }
    }

    #[test]
    fn panel_has_transparent_smooth_edges_and_state_changes() {
        let view = Appearance {
            items: super::super::ALL_ITEMS,
            order: Order::default(),
            bound: !GUN_ENABLED,
            mask: PICKUP_ENABLED | QUICK_ENABLED | WHIP_SWITCH_ENABLED | SIDE_ENABLED,
            cooldown: WHIP_SWITCH_ENABLED,
            switches: true,
            opacity: 255,
        };
        for dpi in [96, 120, 144, 192] {
            let renderer = Renderer::new(dpi, super::super::panel_height(view.items)).unwrap();
            renderer.draw(view).unwrap();
            let frame = capture(&renderer);
            if let Some(path) = std::env::var_os("LVWAN_OVERLAY_PREVIEW") {
                frame
                    .save(std::path::Path::new(&path).join(format!("overlay-d2d-{dpi}.png")))
                    .unwrap();
            }
            assert_eq!(frame.get_pixel(0, 0)[3], 0);
            assert_eq!(frame.get_pixel(50, 50)[3], 255);
            assert!(frame.pixels().any(|p| (1..255).contains(&p[3])));
            let x = super::super::pixels(18, dpi) as u32;
            let y = super::super::pixels(HEADING + ROW / 2, dpi) as u32;
            let center = frame.get_pixel(x, y);
            assert!(center[1] > center[0]);
            assert!((x..x + super::super::pixels(6, dpi) as u32)
                .any(|i| (32..210).contains(&frame.get_pixel(i, y)[1])));
            renderer
                .draw(Appearance {
                    switches: false,
                    mask: 0,
                    ..view
                })
                .unwrap();
            let off = capture(&renderer);
            let center = off.get_pixel(x, y);
            assert!(center[0] > center[1]);
            let track = super::super::pixels(SWITCH_X + SWITCH_W / 2, dpi) as u32;
            assert_ne!(frame.get_pixel(track, y), off.get_pixel(track, y));
        }
    }
}
