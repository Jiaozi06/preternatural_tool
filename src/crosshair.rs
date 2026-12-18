use crate::processes::ForegroundTarget;
use eframe::egui;
use image::{Rgba, RgbaImage};
use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const IMAGE_SCALE: std::ops::RangeInclusive<u32> = 1..=200;

fn clamp_scale(percent: u32) -> u32 {
    percent.clamp(*IMAGE_SCALE.start(), *IMAGE_SCALE.end())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Style {
    Cross,
    Dot,
    Png,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub style: Style,
    pub opacity: u8,
    pub color: [u8; 3],
    pub size: u32,
    pub image_scale: u32,
    pub image_path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            style: Style::Cross,
            opacity: 90,
            color: [255, 76, 91],
            size: 24,
            image_scale: 100,
            image_path: None,
        }
    }
}

fn load_png(path: &Path) -> io::Result<RgbaImage> {
    let mut reader = image::ImageReader::open(path)?;
    reader.set_format(image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    // Keep the largest 200% layer within 4096 pixels per side.
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let mut pixels = reader.decode().map_err(io::Error::other)?.into_rgba8();
    if pixels.pixels().all(|p| p[3] == 0) {
        return Err(io::Error::other("图片完全透明，请换一张 PNG"));
    }
    // Premultiply before interpolation so hidden RGB in transparent pixels
    // cannot bleed into the visible edges of the resized crosshair.
    for pixel in pixels.pixels_mut() {
        *pixel = premultiply(*pixel);
    }
    Ok(pixels)
}

fn premultiply(Rgba([r, g, b, a]): Rgba<u8>) -> Rgba<u8> {
    let scale = |v| ((u16::from(v) * u16::from(a) + 127) / 255) as u8;
    Rgba([scale(r), scale(g), scale(b), a])
}

pub fn scaled_size((w, h): (u32, u32), percent: u32) -> (u32, u32) {
    let percent = clamp_scale(percent);
    let scale = |n: u32| ((n * percent + 50) / 100).max(1);
    (scale(w), scale(h))
}

fn scaled_png(source: &RgbaImage, percent: u32) -> std::borrow::Cow<'_, RgbaImage> {
    let (w, h) = scaled_size(source.dimensions(), percent);
    if (w, h) == source.dimensions() {
        std::borrow::Cow::Borrowed(source)
    } else {
        std::borrow::Cow::Owned(image::imageops::resize(
            source,
            w,
            h,
            image::imageops::FilterType::Triangle,
        ))
    }
}

fn shape(settings: &Settings) -> RgbaImage {
    let size = settings.size.clamp(2, 96);
    let center = size as f32 * 0.5;
    let thickness = ((size / 12).max(1) as f32).min(center);
    let [r, g, b] = settings.color;
    RgbaImage::from_fn(size, size, |x, y| {
        let dx = (x as f32 + 0.5 - center).abs();
        let dy = (y as f32 + 0.5 - center).abs();
        let edge = match settings.style {
            Style::Dot => center - dx.hypot(dy),
            Style::Cross => thickness * 0.5 - dx.min(dy),
            Style::Png => unreachable!(),
        };
        premultiply(Rgba([
            r,
            g,
            b,
            ((edge + 0.5).clamp(0., 1.) * 255.).round() as u8,
        ]))
    })
}

#[derive(Default)]
pub struct Crosshair {
    pub settings: Settings,
    image: Option<RgbaImage>,
    pub error: Option<String>,
    pub preview: Option<egui::TextureHandle>,
    rendered: Option<Settings>,
    pub window: Option<Window>,
}

impl Crosshair {
    pub fn image_size(&self) -> Option<(u32, u32)> {
        self.image.as_ref().map(RgbaImage::dimensions)
    }

    pub fn restore(&mut self, mut settings: Settings) {
        settings.opacity = settings.opacity.min(100);
        settings.size = settings.size.clamp(2, 96);
        settings.image_scale = clamp_scale(settings.image_scale);
        self.settings = settings;
        self.image = None;
        self.rendered = None;
        self.error = None;
        if let Some(path) = self.settings.image_path.clone() {
            self.import(path);
        }
    }

    pub fn import(&mut self, path: PathBuf) {
        match load_png(&path) {
            Ok(image) => {
                self.image = Some(image);
                self.settings.image_path = Some(path);
                self.rendered = None;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("无法读取准心图片，请重新选择 PNG。{e}")),
        }
    }

    pub fn update(&mut self, ctx: &egui::Context, target: &str) {
        let settings = &self.settings;
        if settings.enabled && self.rendered.as_ref() != Some(settings) {
            self.rendered = Some(settings.clone());
            let pixels = match settings.style {
                Style::Png => self
                    .image
                    .as_ref()
                    .map(|image| scaled_png(image, settings.image_scale)),
                _ => Some(std::borrow::Cow::Owned(shape(settings))),
            };
            let pixels = pixels.as_deref();
            self.preview = pixels.map(|p| {
                ctx.load_texture(
                    "crosshair-preview",
                    egui::ColorImage::from_rgba_premultiplied(
                        [p.width() as usize, p.height() as usize],
                        p.as_raw(),
                    ),
                    egui::TextureOptions::LINEAR,
                )
            });
            if let Some(window) = &self.window {
                if let Err(error) = window.draw(pixels, settings.opacity) {
                    self.error = Some(format!("无法绘制准心。{error}"));
                }
            }
            ctx.request_repaint();
        }
        if let Some(window) = &self.window {
            let show = settings.enabled && settings.opacity > 0 && !target.is_empty();
            window.track(show.then_some(target));
        }
    }
}

// UpdateLayeredWindow expects premultiplied BGRA. The global opacity is
// applied separately by Windows so transparent PNG edges retain their alpha.
fn bgra([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    [b, g, r, a]
}

unsafe fn upload(window: HWND, pixels: &RgbaImage, opacity: u8) -> io::Result<()> {
    let size = SIZE {
        cx: pixels.width() as i32,
        cy: pixels.height() as i32,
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
    let mut bits = null_mut();
    let dc = CreateCompatibleDC(null_mut());
    if dc.is_null() {
        return Err(io::Error::last_os_error());
    }
    let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() {
        let error = io::Error::last_os_error();
        DeleteDC(dc);
        return Err(error);
    }
    // A 32-bit DIB has no extra padding between scan lines.
    for (i, p) in pixels.pixels().enumerate() {
        bits.cast::<[u8; 4]>().add(i).write(bgra(p.0));
    }
    let old = SelectObject(dc, bitmap);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: ((u16::from(opacity.min(100)) * 255 + 50) / 100) as u8,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let result = if old.is_null()
        || UpdateLayeredWindow(
            window,
            null_mut(),
            null(),
            &size,
            dc,
            &POINT::default(),
            0,
            &blend,
            ULW_ALPHA,
        ) == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    if !old.is_null() {
        SelectObject(dc, old);
    }
    DeleteObject(bitmap);
    DeleteDC(dc);
    result
}

pub struct Window {
    handle: HWND,
    state: Box<State>,
}

#[derive(Default)]
struct State {
    target: RefCell<Option<(String, ForegroundTarget)>>,
    dimensions: Cell<Option<(i32, i32)>>,
    placement: Cell<Option<(HWND, i32, i32)>>,
}

impl Window {
    pub fn create() -> io::Result<Self> {
        let class: Vec<_> = "LvwanMutationToolbox.Crosshair"
            .encode_utf16()
            .chain([0])
            .collect();
        let state = Box::<State>::default();
        unsafe {
            let instance = GetModuleHandleW(null());
            let descriptor = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&descriptor) == 0 {
                return Err(io::Error::last_os_error());
            }
            let handle = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                instance,
                (&*state as *const State).cast(),
            );
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle, state })
        }
    }

    fn draw(&self, pixels: Option<&RgbaImage>, opacity: u8) -> io::Result<()> {
        self.state.hide(self.handle);
        self.state.dimensions.set(None);
        if let Some(pixels) = pixels {
            unsafe {
                upload(self.handle, pixels, opacity)?;
            }
            self.state
                .dimensions
                .set(Some((pixels.width() as i32, pixels.height() as i32)));
        }
        Ok(())
    }

    fn track(&self, path: Option<&str>) {
        let path = path.filter(|_| self.state.dimensions.get().is_some());
        let mut target = self.state.target.borrow_mut();
        if target.as_ref().map(|(key, _)| key.as_str()) != path {
            *target = path.map(|path| (path.to_owned(), ForegroundTarget::new(path.to_owned())));
            drop(target);
            unsafe {
                if path.is_some() {
                    SetTimer(self.handle, 1, 33, None);
                } else {
                    KillTimer(self.handle, 1);
                }
            }
            self.state.refresh(self.handle);
        } else if path.is_some() && self.state.placement.get().is_none() {
            drop(target);
            self.state.refresh(self.handle);
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.handle, 1);
            DestroyWindow(self.handle);
        }
    }
}

fn origin(hwnd: HWND, (width, height): (i32, i32)) -> Option<POINT> {
    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client) } == 0 || client.right <= 0 || client.bottom <= 0 {
        return None;
    }
    let mut point = POINT {
        x: client.right / 2 - width / 2,
        y: client.bottom / 2 - height / 2,
    };
    (unsafe { ClientToScreen(hwnd, &mut point) } != 0).then_some(point)
}

impl State {
    fn hide(&self, window: HWND) {
        if self.placement.take().is_some() {
            unsafe {
                ShowWindow(window, SW_HIDE);
            }
        }
    }

    fn refresh(&self, window: HWND) {
        let Some(size) = self.dimensions.get() else {
            return self.hide(window);
        };
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() || unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 } {
            return self.hide(window);
        }
        let matches = self
            .target
            .borrow_mut()
            .as_mut()
            .is_some_and(|(_, target)| target.matching_pid() != 0);
        if !matches || unsafe { GetForegroundWindow() } != hwnd {
            return self.hide(window);
        }
        let Some(p) = origin(hwnd, size) else {
            return self.hide(window);
        };
        let placement = Some((hwnd, p.x, p.y));
        if self.placement.get() == placement {
            return;
        }
        if unsafe {
            SetWindowPos(
                window,
                HWND_TOPMOST,
                p.x,
                p.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } != 0
        {
            self.placement.set(placement);
        } else {
            self.hide(window);
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    match message {
        WM_TIMER => {
            if let Some(state) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref()
            {
                state.refresh(window);
            }
            0
        }
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_edges_and_black_pixels_are_preserved() {
        assert_eq!(
            bgra(premultiply(Rgba([255, 40, 10, 128])).0),
            [5, 20, 128, 128]
        );
        assert_eq!(bgra(premultiply(Rgba([255, 255, 255, 0])).0), [0; 4]);
        assert_eq!(bgra([0, 0, 0, 255]), [0, 0, 0, 255]);
        for style in [Style::Cross, Style::Dot] {
            for size in [7, 24, 95, 96] {
                let pixels = shape(&Settings {
                    style,
                    size,
                    ..Default::default()
                });
                assert!(pixels.get_pixel(size / 2, size / 2)[3] > 0);
                assert_eq!(pixels.get_pixel(0, 0)[3], 0);
                assert_eq!(pixels, image::imageops::rotate180(&pixels));
            }
        }
    }

    #[test]
    fn png_scale_persists_and_clamps_to_one_through_two_hundred() {
        let mut c = Crosshair::default();
        assert_eq!(c.settings.image_scale, 100);
        for (requested, expected) in [(0, 1), (1, 1), (19, 19), (100, 100), (200, 200), (201, 200)]
        {
            let settings = Settings {
                image_scale: requested,
                ..Default::default()
            };
            let json = serde_json::to_string(&settings).unwrap();
            c.restore(serde_json::from_str(&json).unwrap());
            assert_eq!(c.settings.image_scale, expected);
            assert_eq!(scaled_size((100, 200), requested), (expected, expected * 2));
        }
        assert_eq!(scaled_size((48, 48), 1), (1, 1));
    }

    #[test]
    fn png_reimport_and_restore_keep_aspect_ratio_and_alpha() {
        let path = std::env::temp_dir().join(format!("lvwan-准心-{}.png", std::process::id()));
        let mut c = Crosshair::default();
        c.settings.style = Style::Png;
        c.settings.enabled = true;
        RgbaImage::from_pixel(512, 128, Rgba([0, 0, 0, 128]))
            .save(&path)
            .unwrap();
        c.import(path.clone());
        let image = c.image.as_ref().unwrap();
        assert_eq!(image.dimensions(), (512, 128));
        assert_eq!(scaled_png(image, 1).dimensions(), (5, 1));
        assert_eq!(scaled_png(image, 100).dimensions(), (512, 128));
        assert_eq!(scaled_png(image, 50).dimensions(), (256, 64));
        assert_eq!(scaled_png(image, 20).dimensions(), (102, 26));
        assert_eq!(scaled_png(image, 200).dimensions(), (1024, 256));
        assert_eq!(scaled_png(image, 200).get_pixel(300, 48)[3], 128);
        assert_eq!(scaled_size((1, 11), 20), (1, 2));
        assert_eq!(scaled_size((40, 25), 150), (60, 38));
        assert_eq!(scaled_size((40, 25), 999), (80, 50));
        assert_eq!(scaled_size((40, 25), 0), (1, 1));
        c.settings.image_scale = 75;
        assert_eq!(image.get_pixel(100, 12)[3], 128);
        RgbaImage::from_pixel(7, 11, Rgba([0, 255, 0, 193]))
            .save(&path)
            .unwrap();
        c.import(path.clone());
        assert_eq!(c.image.as_ref().unwrap().dimensions(), (7, 11));
        let mut reopened = Crosshair::default();
        reopened.restore(c.settings.clone());
        assert_eq!(c.image, reopened.image);
        assert_eq!(reopened.settings.image_scale, 75);
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| reopened.update(ctx, ""));
        assert_eq!(reopened.preview.as_ref().unwrap().size(), [5, 8]);
        std::fs::remove_file(&path).unwrap();
        reopened.restore(c.settings.clone());
        assert!(reopened.image.is_none() && reopened.error.is_some());
        c.import(path);
        assert!(c.error.is_some() && c.image.is_some());
    }

    #[test]
    fn native_layer_is_click_through_and_tracks_the_client_instead_of_the_frame() {
        let layer = Window::create().unwrap();
        unsafe {
            let required = WS_EX_TOPMOST
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;
            assert_eq!(
                GetWindowLongW(layer.handle, GWL_EXSTYLE) as u32 & required,
                required
            );
            assert_eq!(
                SendMessageW(layer.handle, WM_NCHITTEST, 0, 0),
                HTTRANSPARENT as LRESULT
            );
            assert_eq!(
                SendMessageW(layer.handle, WM_MOUSEACTIVATE, 0, 0),
                MA_NOACTIVATE as LRESULT
            );
            let class: Vec<_> = "STATIC".encode_utf16().chain([0]).collect();
            let target = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                100,
                120,
                800,
                600,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!target.is_null());
            for (x, y, w, h, iw, ih) in
                [(100, 120, 800, 600, 24, 24), (-900, -12, 641, 481, 31, 15)]
            {
                assert_ne!(
                    SetWindowPos(
                        target,
                        null_mut(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE
                    ),
                    0
                );
                layer
                    .draw(
                        Some(&RgbaImage::from_pixel(iw, ih, Rgba([0, 0, 0, 128]))),
                        65,
                    )
                    .unwrap();
                let mut bounds = RECT::default();
                assert_ne!(GetWindowRect(layer.handle, &mut bounds), 0);
                assert_eq!(
                    (bounds.right - bounds.left, bounds.bottom - bounds.top),
                    (iw as i32, ih as i32)
                );
                let mut client = RECT::default();
                assert_ne!(GetClientRect(target, &mut client), 0);
                let mut p = origin(target, (iw as i32, ih as i32)).unwrap();
                assert_ne!(ScreenToClient(target, &mut p), 0);
                assert_eq!(
                    (p.x + iw as i32 / 2, p.y + ih as i32 / 2),
                    (client.right / 2, client.bottom / 2)
                );
            }
            DestroyWindow(target);
            layer.track(Some("not-the-foreground-window.exe"));
            assert_eq!(IsWindowVisible(layer.handle), 0);
            layer.track(None);
        }
    }
}
