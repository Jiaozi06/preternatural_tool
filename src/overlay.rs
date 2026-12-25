mod render;
use crate::macros::{
    F_REPEAT_ENABLED, GUN_ENABLED, PICKUP_ENABLED, QUICK_ENABLED, SIDE_ENABLED, SPEAR_ENABLED,
    SPIN_ENABLED, WHIP_ENABLED, WHIP_NO_SLOW_ENABLED, WHIP_SWITCH_ENABLED,
};
use crate::processes::ForegroundTarget;
use render::{Appearance, Renderer};
use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WIDTH: i32 = 192;
const ROW: i32 = 28;
const HEADING: i32 = 40;
const SWITCH_X: i32 = WIDTH - 48;
const SWITCH_W: i32 = 34;
const FEATURES: [(&str, usize); 10] = [
    ("快捷拾取", PICKUP_ENABLED),
    ("长按 F 连点", F_REPEAT_ENABLED),
    ("长枪瞬切", SPEAR_ENABLED),
    ("双鞭", WHIP_ENABLED),
    ("鞭子瞬切", WHIP_SWITCH_ENABLED),
    ("卡鞭子无减速", WHIP_NO_SLOW_ENABLED),
    ("循环切枪", GUN_ENABLED),
    ("转圈圈", SPIN_ENABLED),
    ("快速飞", QUICK_ENABLED),
    ("左右飞", SIDE_ENABLED),
];
const HEIGHT: i32 = HEADING + ROW * FEATURES.len() as i32 + 8;

fn pixels(dip: i32, dpi: u32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

// The native window stays click-through. Share only geometry and click edges
// with the mouse hook, never a Win32 window pointer or an egui lock.
#[derive(Default)]
pub(crate) struct SwitchInput {
    origin: AtomicU64,
    dpi: AtomicUsize,
    available: AtomicUsize,
    pressed: AtomicUsize,
    changes: AtomicUsize,
}

pub(crate) static SWITCHES: SwitchInput = SwitchInput {
    origin: AtomicU64::new(0),
    dpi: AtomicUsize::new(96),
    available: AtomicUsize::new(0),
    pressed: AtomicUsize::new(0),
    changes: AtomicUsize::new(0),
};

impl SwitchInput {
    fn place(&self, (x, y): (i32, i32), available: usize, dpi: u32) {
        let origin = u64::from(x as u32) | (u64::from(y as u32) << 32);
        self.dpi.store(dpi as usize, Relaxed);
        self.origin.store(origin, Relaxed);
        self.available
            .store(available, std::sync::atomic::Ordering::Release);
    }

    fn hide(&self) {
        self.available.store(0, Relaxed);
    }

    fn hit(&self, [x, y]: [i32; 2]) -> usize {
        let available = self.available.load(std::sync::atomic::Ordering::Acquire);
        let origin = self.origin.load(Relaxed);
        if available == 0 {
            return 0;
        }
        let dpi = self.dpi.load(Relaxed) as i64;
        let dip =
            |value: i32, start: i32| ((i64::from(value) - i64::from(start)) * 96 / dpi) as i32;
        let x = dip(x, origin as i32);
        if !(SWITCH_X - 2..SWITCH_X + SWITCH_W + 2).contains(&x) {
            return 0;
        }
        let offset = dip(y, (origin >> 32) as i32).saturating_sub(HEADING);
        if !(2..ROW - 2).contains(&offset.rem_euclid(ROW)) {
            return 0;
        }
        FEATURES
            .get(offset.div_euclid(ROW) as usize)
            .map_or(0, |&(_, bit)| bit & available)
    }

    pub(crate) fn left(&self, point: [i32; 2], up: bool, can_click: impl FnOnce() -> bool) -> bool {
        if up {
            let pressed = self.pressed.swap(0, Relaxed);
            if pressed == 0 {
                return false;
            }
            if pressed == self.hit(point) && can_click() {
                self.changes.fetch_xor(pressed, Relaxed);
            }
            // Consume the matching release even after dragging out or switching apps.
            return true;
        }
        let bit = self.hit(point);
        if bit == 0 || !can_click() {
            return false;
        }
        self.pressed.store(bit, Relaxed);
        true
    }

    pub(crate) fn reset_press(&self) {
        self.pressed.store(0, Relaxed);
    }
}

pub struct Overlay {
    window: HWND,
    state: Box<OverlayState>,
}

struct OverlayState {
    target: RefCell<Option<(String, ForegroundTarget)>>,
    live: RefCell<Option<LiveFeatures>>,
    changes: Cell<usize>,
    switches: Cell<bool>,
    bound: Cell<usize>,
    mask: Cell<usize>,
    cooldown: Cell<usize>,
    visible: Cell<bool>,
    position: Cell<(i32, i32, u32)>,
    renderer: RefCell<Option<Renderer>>,
    opacity: Cell<u8>,
}

struct LiveFeatures {
    enabled: Arc<AtomicUsize>,
    cooldown: Arc<AtomicUsize>,
}

impl Overlay {
    pub fn create(opacity: u8) -> io::Result<Self> {
        let class = wide("LvwanMutationToolbox.Overlay");
        let instance = unsafe { GetModuleHandleW(null()) };
        let descriptor = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&descriptor) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let state = Box::new(OverlayState {
            target: RefCell::new(None),
            live: RefCell::new(None),
            changes: Cell::new(0),
            switches: Cell::new(true),
            bound: Cell::new(0),
            mask: Cell::new(0),
            cooldown: Cell::new(0),
            visible: Cell::new(false),
            position: Cell::new((0, 0, 0)),
            renderer: RefCell::new(None),
            opacity: Cell::new(opacity_to_alpha(opacity)),
        });
        let window = unsafe {
            CreateWindowExW(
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
                WIDTH,
                HEIGHT,
                null_mut(),
                null_mut(),
                instance,
                (&*state as *const OverlayState).cast(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        let overlay = Self { window, state };
        unsafe {
            overlay.state.present(window, 96)?;
            if SetTimer(window, 1, 50, None) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(overlay)
    }

    pub fn take_changes(&self) -> usize {
        self.state.apply_clicks();
        self.state.changes.replace(0)
    }

    pub fn update(
        &self,
        target: Option<&str>,
        worker: Option<&crate::Worker>,
        bound: usize,
        switches: bool,
        opacity: u8,
    ) {
        *self.state.live.borrow_mut() = worker.map(|w| LiveFeatures {
            enabled: Arc::clone(&w.enabled),
            cooldown: Arc::clone(&w.cooldown),
        });
        let switches_changed = self.state.switches.replace(switches) != switches;
        let bound_changed = self.state.bound.replace(bound) != bound;
        let mut previous = self.state.target.borrow_mut();
        let path = previous.as_ref().map(|(path, _)| path.as_str());
        let target_changed = path != target;
        if target_changed {
            *previous =
                target.map(|path| (path.to_owned(), ForegroundTarget::new(path.to_owned())));
        }
        drop(previous);
        self.state.refresh_status();
        let opacity = opacity_to_alpha(opacity);
        let opacity_changed = self.state.opacity.replace(opacity) != opacity;
        if target_changed || switches_changed || bound_changed || opacity_changed {
            self.state.refresh(self.window);
        }
    }
}

fn opacity_to_alpha(opacity: u8) -> u8 {
    ((u16::from(opacity.clamp(20, 100)) * 255) / 100) as u8
}

impl Drop for Overlay {
    fn drop(&mut self) {
        SWITCHES.hide();
        unsafe {
            KillTimer(self.window, 1);
            DestroyWindow(self.window);
        }
    }
}

impl OverlayState {
    // A hidden main window may not receive egui frames. Apply clicks on the
    // overlay timer as well, and let the next frame/save consume the same edits.
    fn apply_clicks(&self) {
        let changes = SWITCHES.changes.swap(0, Relaxed) & self.bound.get();
        if changes == 0 || !self.switches.get() {
            return;
        }
        if let Some(live) = self.live.borrow().as_ref() {
            live.enabled.fetch_xor(changes, Relaxed);
            self.changes.set(self.changes.get() ^ changes);
            self.refresh_status();
        }
    }

    fn refresh_status(&self) {
        if let Some(live) = self.live.borrow().as_ref() {
            self.mask.set(live.enabled.load(Relaxed));
            self.cooldown.set(live.cooldown.load(Relaxed));
        }
    }

    fn present(&self, window: HWND, dpi: u32) -> io::Result<()> {
        let view = Appearance {
            bound: self.bound.get(),
            mask: self.mask.get(),
            cooldown: self.cooldown.get(),
            switches: self.switches.get(),
            opacity: self.opacity.get(),
        };
        let mut slot = self.renderer.borrow_mut();
        if slot.as_ref().is_none_or(|renderer| renderer.dpi != dpi) {
            *slot = Some(Renderer::new(dpi)?);
        }
        let result = slot.as_mut().unwrap().update(window, view);
        if result.is_err() {
            // Recreate the device resources on the next tick after a display reset.
            *slot = None;
        }
        result
    }

    fn hide(&self, window: HWND) {
        if self.visible.replace(false) {
            SWITCHES.hide();
            unsafe { ShowWindow(window, SW_HIDE) };
        }
    }

    fn refresh(&self, window: HWND) {
        self.apply_clicks();
        let matched = self
            .target
            .borrow_mut()
            .as_mut()
            .is_some_and(|(_, target)| target.matching_pid() != 0);
        if !matched {
            return self.hide(window);
        }
        self.refresh_status();
        let monitor = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return;
        }
        let (mut dpi, mut vertical) = (96, 96);
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical) } < 0
            || !(96..=768).contains(&dpi)
        {
            dpi = 96;
        }
        if self.present(window, dpi).is_err() {
            return self.hide(window);
        }
        let work = info.rcWork;
        let height = pixels(HEIGHT, dpi);
        let x = work.left + pixels(18, dpi);
        let y = (work.top + (work.bottom - work.top) * 2 / 3 - height / 2)
            .min((work.bottom - height).max(work.top))
            .max(work.top);
        if (self.visible.get() && self.position.get() == (x, y, dpi))
            || unsafe {
                SetWindowPos(
                    window,
                    HWND_TOPMOST,
                    x,
                    y,
                    pixels(WIDTH, dpi),
                    height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            } != 0
        {
            self.position.set((x, y, dpi));
            self.visible.set(true);
            if self.switches.get() {
                SWITCHES.place((x, y), self.bound.get(), dpi);
            } else {
                SWITCHES.hide();
            }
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
    let state = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const OverlayState).as_ref();
    match (message, state) {
        (WM_TIMER, Some(state)) => {
            state.refresh(window);
            0
        }
        (WM_ERASEBKGND, _) => 1,
        (WM_NCHITTEST, _) => HTTRANSPARENT as LRESULT,
        (WM_MOUSEACTIVATE, _) => MA_NOACTIVATE as LRESULT,
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_click_on_the_same_visible_switch_toggles() {
        let input = SwitchInput::default();
        let origin = (-1850, -400);
        let center = |i| {
            [
                origin.0 + SWITCH_X + SWITCH_W / 2,
                origin.1 + HEADING + ROW * i + ROW / 2,
            ]
        };
        assert!(!input.left(center(0), false, || panic!("hidden")));
        input.place(origin, !GUN_ENABLED, 96);
        assert!(!input.left(center(6), false, || panic!("unbound")));
        let [x, y] = center(0);
        for point in [[x - 40, y], [x, y - ROW], [x, y + ROW / 2], center(10)] {
            assert!(!input.left(point, false, || panic!("outside switch")));
        }
        assert!(!input.left(center(0), false, || false));
        assert!(!input.left(center(0), true, || true));
        assert!(input.left(center(0), false, || true));
        assert!(input.left(center(1), true, || true));
        assert!(input.left(center(0), false, || true));
        assert!(input.left(center(0), true, || false));
        assert!(input.left(center(0), false, || true));
        input.hide();
        assert!(input.left(center(0), true, || true));
        assert_eq!(input.changes.load(Relaxed), 0);
        input.place(origin, usize::MAX, 96);
        for (i, (_, bit)) in FEATURES.into_iter().enumerate() {
            let point = center(i as i32);
            assert!(input.left(point, false, || true));
            assert!(input.left(point, true, || true));
            assert!(!input.left(point, true, || true));
            assert_eq!(input.changes.swap(0, Relaxed), bit);
        }
    }

    #[test]
    fn switches_track_physical_pixels_on_scaled_monitors() {
        let input = SwitchInput::default();
        for dpi in [96, 120, 144, 192] {
            input.place((-1750, 230), usize::MAX, dpi);
            for (i, (_, bit)) in FEATURES.into_iter().enumerate() {
                let x = -1750 + pixels(SWITCH_X + SWITCH_W / 2, dpi);
                let y = 230 + pixels(HEADING + ROW * i as i32 + ROW / 2, dpi);
                assert_eq!(input.hit([x, y]), bit);
                assert_eq!(input.hit([x - pixels(28, dpi), y]), 0);
                assert_eq!(input.hit([x, y + pixels(ROW / 2, dpi)]), 0);
            }
        }
    }

    #[test]
    fn floating_status_window_does_not_activate_or_capture_input() {
        let overlay = Overlay::create(90).unwrap();
        let attributes = unsafe { GetWindowLongW(overlay.window, GWL_EXSTYLE) } as u32;
        let required =
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        assert_eq!(attributes & required, required);
        assert_eq!(unsafe { IsWindowVisible(overlay.window) }, 0);
        for dpi in [120, 144, 192, 96] {
            overlay.state.present(overlay.window, dpi).unwrap();
            let mut size = windows_sys::Win32::Foundation::RECT::default();
            assert_ne!(unsafe { GetWindowRect(overlay.window, &mut size) }, 0);
            assert_eq!(size.right - size.left, pixels(WIDTH, dpi));
            assert_eq!(size.bottom - size.top, pixels(HEIGHT, dpi));
        }
        assert_eq!(
            unsafe { SendMessageW(overlay.window, WM_NCHITTEST, 0, 0) },
            HTTRANSPARENT as LRESULT
        );
        overlay.update(None, None, PICKUP_ENABLED | QUICK_ENABLED, true, 90);
        assert_eq!(overlay.state.bound.get(), PICKUP_ENABLED | QUICK_ENABLED);
        let enabled = Arc::new(AtomicUsize::new(PICKUP_ENABLED));
        *overlay.state.live.borrow_mut() = Some(LiveFeatures {
            enabled: Arc::clone(&enabled),
            cooldown: Arc::new(AtomicUsize::new(QUICK_ENABLED)),
        });
        SWITCHES
            .changes
            .store(PICKUP_ENABLED | QUICK_ENABLED | GUN_ENABLED, Relaxed);
        unsafe { SendMessageW(overlay.window, WM_TIMER, 1, 0) };
        assert_eq!(enabled.load(Relaxed), QUICK_ENABLED);
        assert_eq!(overlay.state.mask.get(), QUICK_ENABLED);
        assert_eq!(overlay.state.cooldown.get(), QUICK_ENABLED);
        assert_eq!(overlay.take_changes(), PICKUP_ENABLED | QUICK_ENABLED);
        assert_eq!(overlay.take_changes(), 0);
        overlay.state.switches.set(false);
        SWITCHES.changes.store(QUICK_ENABLED, Relaxed);
        assert_eq!(overlay.take_changes(), 0);
        assert_eq!(enabled.load(Relaxed), QUICK_ENABLED);
    }
}
