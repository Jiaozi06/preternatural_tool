mod render;
use crate::macros::{
    DISCARD_ENABLED, F_REPEAT_ENABLED, GUN_ENABLED, PICKUP_ENABLED, QUICK_ENABLED, SIDE_ENABLED,
    SPEAR_ENABLED, SPIN_ENABLED, WHIP_ENABLED, WHIP_NO_SLOW_ENABLED, WHIP_SWITCH_ENABLED,
};
use crate::processes::ForegroundTarget;
use render::{Appearance, Renderer};
use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WIDTH: i32 = 192;
const ROW: i32 = 28;
const HEADING: i32 = 40;
const SWITCH_X: i32 = WIDTH - 48;
const SWITCH_W: i32 = 34;
pub const FEATURES: [(&str, usize); 11] = [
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
    ("一键丢弃", DISCARD_ENABLED),
];
pub const ALL_ITEMS: usize = (1 << FEATURES.len()) - 1;
const HEADER: usize = 1 << FEATURES.len();
const CANCELLED: usize = HEADER << 1;
const NO_DROP: u64 = 1 << 63;

// Persist feature IDs rather than row numbers. Missing IDs (including newly
// added features) follow the saved ones in their original order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "Vec<usize>", into = "Vec<usize>")]
pub struct Order([usize; FEATURES.len()]);

impl Default for Order {
    fn default() -> Self {
        Self(FEATURES.map(|(_, bit)| bit))
    }
}

impl From<Vec<usize>> for Order {
    fn from(ids: Vec<usize>) -> Self {
        let mut order = Self::default();
        let mut seen = 0;
        let mut index = 0;
        for bit in ids.into_iter().chain(Self::default().0) {
            if bit.is_power_of_two() && bit & ALL_ITEMS != 0 && bit & seen == 0 {
                order.0[index] = bit;
                seen |= bit;
                index += 1;
            }
        }
        order
    }
}

impl From<Order> for Vec<usize> {
    fn from(order: Order) -> Self {
        order.0.to_vec()
    }
}

impl Order {
    pub fn rows(self, items: usize) -> impl Iterator<Item = (&'static str, usize)> {
        self.0
            .into_iter()
            .filter(move |bit| bit & items != 0)
            .filter_map(|bit| FEATURES.iter().copied().find(|(_, id)| *id == bit))
    }

    pub fn move_to(&mut self, from: usize, to: usize) {
        if from < to {
            self.0[from..=to].rotate_left(1);
        } else if from > to {
            self.0[to..=from].rotate_right(1);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Layout {
    pub items: usize,
    pub order: Order,
    pub position: Option<Position>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            items: ALL_ITEMS,
            order: Order::default(),
            position: None,
        }
    }
}

// Keep the offset relative to the game's monitor, not the virtual desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Position {
    x: i32,
    y: i32,
    dpi: u32,
}

#[derive(Clone, Copy)]
struct Bounds {
    work: RECT,
    dpi: u32,
    height: i32,
}

impl Bounds {
    fn clamp(self, (x, y): (i32, i32)) -> (i32, i32) {
        let r = self.work;
        (
            x.clamp(r.left, (r.right - pixels(WIDTH, self.dpi)).max(r.left)),
            y.clamp(r.top, (r.bottom - self.height).max(r.top)),
        )
    }

    fn save(self, point: (i32, i32)) -> Position {
        let (x, y) = self.clamp(point);
        Position {
            x: x - self.work.left,
            y: y - self.work.top,
            dpi: self.dpi,
        }
    }

    fn restore(self, saved: Option<Position>) -> (i32, i32) {
        let r = self.work;
        self.clamp(if let Some(p) = saved {
            let scale = |v: i32| {
                (f64::from(v) * f64::from(self.dpi) / f64::from(p.dpi.max(1))).round() as i32
            };
            (
                r.left.saturating_add(scale(p.x)),
                r.top.saturating_add(scale(p.y)),
            )
        } else {
            (
                r.left + pixels(18, self.dpi),
                r.top + (r.bottom - r.top) * 2 / 3 - self.height / 2,
            )
        })
    }
}

fn panel_height(items: usize) -> i32 {
    HEADING + ROW * (items & ALL_ITEMS).count_ones() as i32 + 8
}

fn pack(x: i32, y: i32) -> u64 {
    u64::from(x as u32) | (u64::from(y as u32) << 32)
}

fn unpack(point: u64) -> (i32, i32) {
    (point as i32, (point >> 32) as i32)
}

fn pixels(dip: i32, dpi: u32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

// The native window stays click-through. Share only geometry and click edges
// with the mouse hook, never a Win32 window pointer or an egui lock.
pub(crate) struct SwitchInput {
    origin: AtomicU64,
    dpi: AtomicUsize,
    available: AtomicUsize,
    row_ids: AtomicU64,
    grab: AtomicU64,
    dropped: AtomicU64,
    pressed: AtomicUsize,
    changes: AtomicUsize,
}

pub(crate) static SWITCHES: SwitchInput = SwitchInput::new();

impl SwitchInput {
    const fn new() -> Self {
        Self {
            origin: AtomicU64::new(0),
            dpi: AtomicUsize::new(96),
            available: AtomicUsize::new(0),
            row_ids: AtomicU64::new(0),
            grab: AtomicU64::new(0),
            dropped: AtomicU64::new(NO_DROP),
            pressed: AtomicUsize::new(0),
            changes: AtomicUsize::new(0),
        }
    }
    fn place(&self, (x, y): (i32, i32), available: usize, dpi: u32, layout: Layout) {
        let origin = pack(x, y);
        // Publish the whole hit map at once. Each nibble is a 1-based
        // feature bit number, with zero reserved for an empty row.
        const { assert!(FEATURES.len() <= 15) };
        let row_ids = layout
            .order
            .rows(layout.items)
            .enumerate()
            .fold(0u64, |ids, (i, (_, bit))| {
                ids | (u64::from(bit.trailing_zeros() + 1) << (4 * i))
            });
        self.row_ids.store(row_ids, Relaxed);
        self.dpi.store(dpi as usize, Relaxed);
        self.origin.store(origin, Relaxed);
        self.available.store(
            (available & ALL_ITEMS) | HEADER,
            std::sync::atomic::Ordering::Release,
        );
    }

    fn hide(&self) {
        self.available.store(0, Relaxed);
        // Still swallow the matching release after losing focus mid-drag.
        let _ = self
            .pressed
            .compare_exchange(HEADER, CANCELLED, Relaxed, Relaxed);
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
        let y = dip(y, (origin >> 32) as i32);
        if (6..WIDTH - 6).contains(&x) && (3..HEADING - 3).contains(&y) {
            return HEADER;
        }
        if !(SWITCH_X - 2..SWITCH_X + SWITCH_W + 2).contains(&x) {
            return 0;
        }
        let offset = y.saturating_sub(HEADING);
        if !(2..ROW - 2).contains(&offset.rem_euclid(ROW)) {
            return 0;
        }
        let row = offset.div_euclid(ROW) as usize;
        if row >= FEATURES.len() {
            return 0;
        }
        let id = (self.row_ids.load(Relaxed) >> (4 * row)) & 15;
        if id == 0 {
            0
        } else {
            (1 << (id - 1)) & available
        }
    }

    fn drag_origin(&self, [x, y]: [i32; 2]) -> (i32, i32) {
        let (dx, dy) = unpack(self.grab.load(Relaxed));
        (x.saturating_sub(dx), y.saturating_sub(dy))
    }

    fn take_drop(&self) -> Option<(i32, i32)> {
        let point = self.dropped.swap(NO_DROP, Relaxed);
        (point != NO_DROP).then(|| unpack(point))
    }

    pub(crate) fn left(&self, point: [i32; 2], up: bool, can_click: impl FnOnce() -> bool) -> bool {
        if up {
            let pressed = self.pressed.load(Relaxed);
            if pressed == 0 {
                return false;
            }
            if pressed == HEADER {
                if can_click() && self.available.load(Relaxed) != 0 {
                    let (x, y) = self.drag_origin(point);
                    self.dropped.store(pack(x, y), Relaxed);
                }
            } else if pressed == self.hit(point) && can_click() {
                self.changes.fetch_xor(pressed, Relaxed);
            }
            self.pressed.store(0, std::sync::atomic::Ordering::Release);
            // Consume the matching release even after dragging out or switching apps.
            return true;
        }
        let bit = self.hit(point);
        if bit == 0 || !can_click() {
            return false;
        }
        if bit == HEADER {
            let (x, y) = unpack(self.origin.load(Relaxed));
            self.grab.store(pack(point[0] - x, point[1] - y), Relaxed);
        }
        self.pressed
            .store(bit, std::sync::atomic::Ordering::Release);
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
    layout: Rc<Cell<Layout>>,
    bounds: Cell<Option<Bounds>>,
    dragging: Cell<bool>,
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
    pub fn create(opacity: u8, layout: Rc<Cell<Layout>>) -> io::Result<Self> {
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
            layout,
            bounds: Cell::new(None),
            dragging: Cell::new(false),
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
                panel_height(state.layout.get().items),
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
        if let (Some(origin), Some(bounds)) = (SWITCHES.take_drop(), self.bounds.get()) {
            let mut layout = self.layout.get();
            layout.position = Some(bounds.save(origin));
            self.layout.set(layout);
        }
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
            items: self.layout.get().items,
            order: self.layout.get().order,
            bound: self.bound.get(),
            mask: self.mask.get(),
            cooldown: self.cooldown.get(),
            switches: self.switches.get(),
            opacity: self.opacity.get(),
        };
        let mut slot = self.renderer.borrow_mut();
        let height = panel_height(view.items);
        if slot
            .as_ref()
            .is_none_or(|renderer| renderer.dpi != dpi || renderer.height != height)
        {
            *slot = Some(Renderer::new(dpi, height)?);
        }
        let result = slot.as_mut().unwrap().update(window, view);
        if result.is_err() {
            // Recreate the device resources on the next tick after a display reset.
            *slot = None;
        }
        result
    }

    fn hide(&self, window: HWND) {
        self.set_dragging(window, false);
        if self.visible.replace(false) {
            SWITCHES.hide();
            unsafe { ShowWindow(window, SW_HIDE) };
        }
    }

    fn set_dragging(&self, window: HWND, dragging: bool) {
        if self.dragging.replace(dragging) != dragging {
            unsafe {
                SetTimer(window, 1, if dragging { 16 } else { 50 }, None);
            }
        }
    }

    fn refresh(&self, window: HWND) {
        let dragging = SWITCHES.pressed.load(std::sync::atomic::Ordering::Acquire) == HEADER;
        self.apply_clicks();
        let layout = self.layout.get();
        let matched = self
            .target
            .borrow_mut()
            .as_mut()
            .is_some_and(|(_, target)| target.matching_pid() != 0);
        if !matched || layout.items == 0 {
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
        let height = pixels(panel_height(layout.items), dpi);
        let bounds = Bounds {
            work: info.rcWork,
            dpi,
            height,
        };
        self.bounds.set(Some(bounds));
        self.set_dragging(window, dragging);
        let mut cursor = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        let (x, y) = if dragging
            && unsafe { GetCursorInfo(&mut cursor) != 0 && cursor.flags == CURSOR_SHOWING }
        {
            bounds.clamp(SWITCHES.drag_origin([cursor.ptScreenPos.x, cursor.ptScreenPos.y]))
        } else {
            bounds.restore(layout.position)
        };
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
            let available = if self.switches.get() {
                self.bound.get()
            } else {
                0
            };
            SWITCHES.place((x, y), available, dpi, layout);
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
        let input = SwitchInput::new();
        let origin = (-1850, -400);
        let center = |i| {
            [
                origin.0 + SWITCH_X + SWITCH_W / 2,
                origin.1 + HEADING + ROW * i + ROW / 2,
            ]
        };
        assert!(!input.left(center(0), false, || panic!("hidden")));
        input.place(origin, !GUN_ENABLED, 96, Layout::default());
        assert!(!input.left(center(6), false, || panic!("unbound")));
        let [x, y] = center(0);
        for point in [
            [x - 40, y],
            [x, origin.1 - 1],
            [x, y + ROW / 2],
            center(FEATURES.len() as i32),
        ] {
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
        input.place(origin, usize::MAX, 96, Layout::default());
        for (i, (_, bit)) in FEATURES.into_iter().enumerate() {
            let point = center(i as i32);
            assert!(input.left(point, false, || true));
            assert!(input.left(point, true, || true));
            assert!(!input.left(point, true, || true));
            assert_eq!(input.changes.swap(0, Relaxed), bit);
        }
    }

    #[test]
    fn heading_drag_retains_grab_offset_and_never_flips_a_switch() {
        let input = SwitchInput::new();
        let layout = Layout {
            items: SIDE_ENABLED,
            ..Layout::default()
        };
        input.place((-800, 80), 0, 144, layout);
        assert!(!input.left([-755, 100], false, || false));
        assert!(input.left([-755, 100], false, || true));
        assert_eq!(input.drag_origin([-560, 421]), (-605, 401));
        input.place((-605, 401), SIDE_ENABLED, 144, layout);
        assert!(input.left([-364, 482], true, || true));
        assert_eq!(input.take_drop(), Some((-409, 462)));
        assert_eq!(input.changes.load(Relaxed), 0);
        assert!(input.left([-559, 421], false, || true));
        input.hide();
        assert!(input.left([-200, 490], true, || true));
        assert_eq!(input.take_drop(), None);
    }

    #[test]
    fn old_layout_and_invalid_order_restore_each_feature_once() {
        let old: Layout = serde_json::from_str(r#"{"items":5}"#).unwrap();
        assert_eq!(old.order, Order::default());
        let mut layout: Layout = serde_json::from_str(r#"{"order":[8,0,8,3,2048,4]}"#).unwrap();
        assert_eq!(
            &layout.order.0[..3],
            &[SIDE_ENABLED, QUICK_ENABLED, PICKUP_ENABLED]
        );
        let mut all = Vec::from(layout.order);
        all.sort_unstable();
        assert_eq!(all, (0..FEATURES.len()).map(|i| 1 << i).collect::<Vec<_>>());
        layout.order.move_to(0, 9);
        layout.order.move_to(9, 0);
        assert_eq!(layout.order.0[0], SIDE_ENABLED);
    }

    #[test]
    fn reordered_rows_toggle_only_the_displayed_feature() {
        let input = SwitchInput::new();
        let mut layout = Layout {
            items: PICKUP_ENABLED | QUICK_ENABLED | WHIP_ENABLED,
            order: Order::from(vec![QUICK_ENABLED, SIDE_ENABLED, WHIP_ENABLED]),
            ..Default::default()
        };
        for dpi in [96, 120, 144, 192] {
            input.place((-700, 100), ALL_ITEMS, dpi, layout);
            for (row, bit) in [QUICK_ENABLED, WHIP_ENABLED, PICKUP_ENABLED]
                .into_iter()
                .enumerate()
            {
                let point = [
                    -700 + pixels(SWITCH_X + 12, dpi),
                    100 + pixels(HEADING + ROW * row as i32 + ROW / 2, dpi),
                ];
                assert!(input.left(point, false, || true));
                assert!(input.left(point, true, || true));
                assert_eq!(input.changes.swap(0, Relaxed), bit);
            }
        }
        layout.items |= SIDE_ENABLED;
        input.place((0, 0), ALL_ITEMS, 96, layout);
        assert_eq!(input.hit([SWITCH_X + 12, HEADING + ROW + 10]), SIDE_ENABLED);
    }

    #[test]
    fn filtered_rows_match_compact_hit_boxes() {
        let input = SwitchInput::new();
        let items = WHIP_SWITCH_ENABLED | QUICK_ENABLED | SIDE_ENABLED;
        let layout = Layout {
            items,
            ..Layout::default()
        };
        input.place((0, 0), !QUICK_ENABLED, 96, layout);
        let hit = |i| input.hit([SWITCH_X + 12, HEADING + ROW * i + 14]);
        assert_eq!(panel_height(items), HEADING + 3 * ROW + 8);
        assert_eq!(
            [hit(0), hit(1), hit(2), hit(3)],
            [WHIP_SWITCH_ENABLED, 0, SIDE_ENABLED, 0]
        );
        input.place((0, 0), 0, 96, layout);
        assert_eq!(hit(0), 0);
        assert_eq!(input.hit([20, 20]), HEADER);
    }

    #[test]
    fn layout_reopens_inside_game_monitor_after_dpi_or_size_change() {
        let screen = Bounds {
            work: RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1040,
            },
            dpi: 96,
            height: panel_height(ALL_ITEMS),
        };
        let layout = Layout {
            items: QUICK_ENABLED,
            position: Some(screen.save((-1520, 300))),
            ..Layout::default()
        };
        let saved: Layout = serde_json::from_str(&serde_json::to_string(&layout).unwrap()).unwrap();
        assert_eq!(saved, layout);
        assert_eq!(screen.restore(saved.position), (-1520, 300));
        let other = Bounds {
            work: RECT {
                left: 0,
                top: 40,
                right: 1600,
                bottom: 940,
            },
            dpi: 144,
            height: 492,
        };
        assert_eq!(other.restore(saved.position), (600, 448));
        assert_eq!(other.clamp((-90, 4050)), (0, 448));
        assert_eq!(other.clamp((3000, 0)), (1312, 40));
        assert_eq!(screen.restore(None).0, -1902);
    }

    #[test]
    fn switches_track_physical_pixels_on_scaled_monitors() {
        let input = SwitchInput::new();
        for dpi in [96, 120, 144, 192] {
            input.place((-1750, 230), usize::MAX, dpi, Layout::default());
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
        let overlay = Overlay::create(90, Rc::default()).unwrap();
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
            assert_eq!(size.bottom - size.top, pixels(panel_height(ALL_ITEMS), dpi));
        }
        assert_eq!(
            unsafe { SendMessageW(overlay.window, WM_NCHITTEST, 0, 0) },
            HTTRANSPARENT as LRESULT
        );
        overlay.update(None, None, PICKUP_ENABLED | QUICK_ENABLED, true, 90);
        assert_eq!(overlay.state.bound.get(), PICKUP_ENABLED | QUICK_ENABLED);
        overlay.state.bounds.set(Some(Bounds {
            work: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi: 96,
            height: panel_height(ALL_ITEMS),
        }));
        SWITCHES.dropped.store(pack(384, 152), Relaxed);
        overlay.take_changes();
        assert_eq!(
            overlay.state.layout.get().position,
            Some(Position {
                x: 384,
                y: 152,
                dpi: 96
            })
        );
        overlay.state.layout.set(Layout {
            items: QUICK_ENABLED | PICKUP_ENABLED,
            ..Layout::default()
        });
        overlay.state.present(overlay.window, 96).unwrap();
        let mut size = RECT::default();
        assert_ne!(unsafe { GetWindowRect(overlay.window, &mut size) }, 0);
        assert_eq!(size.bottom - size.top, HEADING + ROW * 2 + 8);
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
