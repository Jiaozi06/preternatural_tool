use crate::diagnostics;
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorInfo, MsgWaitForMultipleObjectsEx, PeekMessageW, CURSORINFO,
    CURSOR_SHOWING, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_MOUSEMOVE, WM_QUIT,
};

const WHEEL: u32 = 0x0800;
const KEY_UP: u32 = 0x0002;
const SCAN_CODE: u32 = 0x0008;

#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    x: i32,
    y: i32,
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeyboardInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
union InputData {
    mouse: MouseInput,
    keyboard: KeyboardInput,
}

#[repr(C)]
pub struct Input {
    kind: u32,
    data: InputData,
}

#[repr(C)]
struct HookKey {
    vk: u32,
    scan: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
struct HookMouse {
    point: [i32; 2],
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[link(name = "user32")]
extern "system" {
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
    fn MapVirtualKeyW(code: u32, kind: u32) -> u32;
    fn GetAsyncKeyState(code: i32) -> i16;
    fn SetWindowsHookExW(
        kind: i32,
        callback: extern "system" fn(i32, usize, isize) -> isize,
        module: *mut c_void,
        thread: u32,
    ) -> *mut c_void;
    fn CallNextHookEx(hook: *mut c_void, code: i32, wparam: usize, lparam: isize) -> isize;
    fn UnhookWindowsHookEx(hook: *mut c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(module: *const u16) -> *mut c_void;
}

pub fn send(inputs: &[Input]) -> io::Result<()> {
    let count = inputs.len() as u32;
    let start = Instant::now();
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size_of::<Input>() as i32) };
    let error = (sent != count).then(io::Error::last_os_error);
    diagnostics::SEND.record(start.elapsed());
    if let Some(error) = error {
        return Err(io::Error::other(format!(
            "Windows 仅发送了 {sent}/{count} 个输入事件（{error}）"
        )));
    }
    Ok(())
}

pub fn scan(vk: u32) -> io::Result<u16> {
    let scan = unsafe { MapVirtualKeyW(vk, 0) } as u16;
    if scan == 0 {
        return Err(io::Error::other("无法获取按键扫描码"));
    }
    Ok(scan)
}

pub fn key(scan: u16, up: bool) -> Input {
    Input {
        kind: 1,
        data: InputData {
            keyboard: KeyboardInput {
                vk: 0,
                scan,
                flags: SCAN_CODE | if up { KEY_UP } else { 0 },
                time: 0,
                extra: OWN_INPUT,
            },
        },
    }
}

fn mouse(flags: u32, data: u32) -> Input {
    Input {
        kind: 0,
        data: InputData {
            mouse: MouseInput {
                x: 0,
                y: 0,
                data,
                flags,
                time: 0,
                extra: OWN_INPUT,
            },
        },
    }
}

pub fn wheel_down() -> Input {
    mouse(WHEEL, (-120_i32) as u32)
}

pub fn mouse_move(dx: i32, dy: i32) -> Input {
    Input {
        kind: 0,
        data: InputData {
            mouse: MouseInput {
                x: dx,
                y: dy,
                data: 0,
                flags: 0x0001,
                time: 0,
                extra: OWN_INPUT,
            },
        },
    }
}

pub fn mouse_button(vk: u32, up: bool) -> Option<Input> {
    let (down_flag, data) = match vk {
        1 => (0x0002, 0),
        2 => (0x0008, 0),
        4 => (0x0020, 0),
        5 => (0x0080, 1),
        6 => (0x0080, 2),
        _ => return None,
    };
    Some(mouse(if up { down_flag << 1 } else { down_flag }, data))
}

pub const HOTKEY_COUNT: usize = 11;
static BINDINGS: [AtomicUsize; HOTKEY_COUNT] = [const { AtomicUsize::new(0) }; HOTKEY_COUNT];
static SPACE_DOWN: AtomicUsize = AtomicUsize::new(0);
static LEFT_PRESSED: AtomicBool = AtomicBool::new(false);
static LEFT_DOWN: AtomicBool = AtomicBool::new(false);
const OWN_INPUT: usize = 0x57464D;
pub const VK_F: u32 = 0x46;
static F_DOWN: AtomicBool = AtomicBool::new(false);
static F_REPEAT: AtomicBool = AtomicBool::new(false);
static F_PRESS_ID: AtomicUsize = AtomicUsize::new(0);
static DISCARD_RELEASED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicUsize = AtomicUsize::new(0);
static TARGET_PID: AtomicUsize = AtomicUsize::new(0);
static PASSED_THROUGH: AtomicUsize = AtomicUsize::new(0);
static CAPTURED: AtomicUsize = AtomicUsize::new(0);
// Low bits hold active buttons, high bits latch edges until the worker reads them.
// Publishing both in one atomic operation prevents double triggers across threads.
const EDGE_SHIFT: u32 = 16;
static BUTTONS: AtomicUsize = AtomicUsize::new(0);
static HOOK_ACTIVITY: AtomicUsize = AtomicUsize::new(0);

pub struct HookWatch {
    next_check: Instant,
    last_sample: Option<(u32, usize)>,
    missed_checks: u8,
}

impl HookWatch {
    pub fn new() -> Self {
        Self {
            next_check: Instant::now(),
            last_sample: None,
            missed_checks: 0,
        }
    }

    pub fn needs_refresh(&mut self, now: Instant) -> bool {
        if now < self.next_check {
            return false;
        }
        self.next_check = now + Duration::from_secs(1);
        let mut input = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut input) } == 0 {
            self.last_sample = None;
            self.missed_checks = 0;
            return false;
        }
        self.observe(input.dwTime, HOOK_ACTIVITY.load(Relaxed))
    }

    fn observe(&mut self, input: u32, activity: usize) -> bool {
        if self.last_sample.replace((input, activity)).is_some_and(
            |(previous_input, previous_activity)| {
                input != previous_input && activity == previous_activity
            },
        ) {
            self.missed_checks = self.missed_checks.saturating_add(1);
        } else {
            self.missed_checks = 0;
        }
        self.missed_checks >= 3
    }
}

fn matches_foreground() -> bool {
    let pid = TARGET_PID.load(Relaxed);
    pid != 0 && crate::processes::foreground_pid() as usize == pid
}

pub fn release_discard_trigger() -> io::Result<()> {
    // The initial physical key-down already reached the game. End it before
    // selecting 1 and ignore the later physical up during a synthetic G tap.
    send(&[key(scan(crate::discard::VK_G)?, true)])?;
    DISCARD_RELEASED.store(true, Relaxed);
    Ok(())
}

fn handle_button(vk: u32, up: bool, foreground: bool) -> bool {
    if vk == 0 {
        return false;
    }
    let Some(index) = BINDINGS
        .iter()
        .position(|binding| binding.load(Relaxed) == vk as usize)
    else {
        return false;
    };
    let bit = 1 << index;
    let discard = bit == crate::macros::DISCARD_ENABLED;
    if up {
        PASSED_THROUGH.fetch_and(!bit, Relaxed);
        BUTTONS.fetch_and(!bit, Relaxed);
        let captured = CAPTURED.fetch_and(!bit, Relaxed) & bit != 0;
        return captured && (!discard || DISCARD_RELEASED.swap(false, Relaxed));
    }
    // A held key keeps its original routing through auto-repeat and key-up.
    if CAPTURED.load(Relaxed) & bit != 0 {
        return true;
    }
    if PASSED_THROUGH.load(Relaxed) & bit != 0 {
        return false;
    }
    if !foreground || ENABLED.load(Relaxed) & bit == 0 || (discard && shortcut_modifier_down()) {
        PASSED_THROUGH.fetch_or(bit, Relaxed);
        return false;
    }
    if discard {
        DISCARD_RELEASED.store(false, Relaxed);
    }
    CAPTURED.fetch_or(bit, Relaxed);
    BUTTONS.fetch_or(bit | (bit << EDGE_SHIFT), Relaxed);
    // G is also the native drop key. Pass the first down immediately,
    // swallowing only Windows auto-repeat while we track the hold.
    !discard
}

fn read_buttons(enabled: usize, is_down: impl Fn(u32) -> bool) -> (usize, usize) {
    // Consumed presses never reach Windows' async key state. Wait for their
    // hook key-up, even across focus changes, so auto-repeat isn't a new press.
    let passed_through = PASSED_THROUGH.load(Relaxed);
    if passed_through != 0 {
        for (index, binding) in BINDINGS.iter().enumerate() {
            let bit = 1 << index;
            if passed_through & bit != 0 && !is_down(binding.load(Relaxed) as u32) {
                PASSED_THROUGH.fetch_and(!bit, Relaxed);
            }
        }
    }
    if enabled & crate::macros::F_REPEAT_ENABLED == 0 {
        F_REPEAT.store(false, Relaxed);
    }
    let mask = enabled & ((1 << EDGE_SHIFT) - 1);
    let snapshot = BUTTONS.fetch_and(mask, Relaxed);
    (snapshot & mask, (snapshot >> EDGE_SHIFT) & mask)
}

extern "system" fn keyboard_hook(code: i32, message: usize, data: isize) -> isize {
    let started = Instant::now();
    let result = route_keyboard(code, message, data);
    diagnostics::KEYBOARD_CHAIN.record(started.elapsed());
    result
}

fn record_delivery(time: u32, metric: &diagnostics::Peak) {
    let ms = unsafe { GetTickCount() }.wrapping_sub(time);
    // Ignore unset timestamps and clock mismatches from virtual input devices.
    if time != 0 && ms < 60_000 {
        metric.record(Duration::from_millis(ms.into()));
    }
}

fn route_keyboard(code: i32, message: usize, data: isize) -> isize {
    if code == 0 && matches!(message, 0x0100 | 0x0101 | 0x0104 | 0x0105) {
        HOOK_ACTIVITY.fetch_add(1, Relaxed);
        let event = unsafe { &*(data as *const HookKey) };
        if event.flags & 0x10 == 0 {
            record_delivery(event.time, &diagnostics::KEYBOARD_QUEUE);
        }
        if event.flags & 0x10 == 0 || event.extra != OWN_INPUT {
            let up = matches!(message, 0x0101 | 0x0105);
            if event.vk == 0x20 {
                SPACE_DOWN.store(usize::from(!up), Relaxed);
            }
            let foreground = matches_foreground();
            if event.vk == VK_F && track_f(up, foreground) {
                return 1;
            }
            if handle_button(event.vk, up, foreground) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn shortcut_modifier_down() -> bool {
    [0x11, 0x12, 0x5b, 0x5c]
        .into_iter()
        .any(|vk| unsafe { GetAsyncKeyState(vk) } < 0)
}

fn track_f(up: bool, foreground: bool) -> bool {
    if up {
        F_DOWN.store(false, Relaxed);
        F_REPEAT.store(false, Relaxed);
        return false;
    }
    if F_DOWN.swap(true, Relaxed) {
        return foreground && F_REPEAT.load(Relaxed);
    }
    let enabled = ENABLED.load(Relaxed);
    let already_bound = BINDINGS.iter().enumerate().any(|(index, binding)| {
        enabled & (1 << index) != 0 && binding.load(Relaxed) == VK_F as usize
    });
    if foreground
        && enabled & crate::macros::F_REPEAT_ENABLED != 0
        && !already_bound
        && !shortcut_modifier_down()
    {
        F_PRESS_ID.fetch_add(1, Relaxed);
        F_REPEAT.store(true, Relaxed);
    }
    false
}

fn mouse_hook_button(message: usize, data: u32) -> Option<(u32, bool)> {
    match message {
        0x0204 | 0x0205 => Some((2, message == 0x0205)),
        0x0207 | 0x0208 => Some((4, message == 0x0208)),
        0x020b | 0x020c => match data >> 16 {
            1 => Some((5, message == 0x020c)),
            2 => Some((6, message == 0x020c)),
            _ => None,
        },
        _ => None,
    }
}

extern "system" fn mouse_hook(code: i32, message: usize, data: isize) -> isize {
    if code != 0 {
        return unsafe { CallNextHookEx(null_mut(), code, message, data) };
    }
    HOOK_ACTIVITY.fetch_add(1, Relaxed);
    if message == WM_MOUSEMOVE as usize {
        return unsafe { CallNextHookEx(null_mut(), code, message, data) };
    }
    let started = Instant::now();
    let result = route_mouse_button(code, message, data);
    diagnostics::MOUSE_CHAIN.record(started.elapsed());
    result
}

fn route_mouse_button(code: i32, message: usize, data: isize) -> isize {
    let event = unsafe { &*(data as *const HookMouse) };
    if event.flags & 1 == 0 {
        record_delivery(event.time, &diagnostics::MOUSE_QUEUE);
    }
    if event.flags & 1 == 0 || event.extra != OWN_INPUT {
        if matches!(message, 0x0201 | 0x0202)
            && crate::overlay::SWITCHES.left(event.point, message == 0x0202, || {
                let mut cursor = CURSORINFO {
                    cbSize: size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                matches_foreground()
                    && unsafe { GetCursorInfo(&mut cursor) != 0 && cursor.flags == CURSOR_SHOWING }
            })
        {
            return 1;
        }
        if message == 0x0201 {
            LEFT_DOWN.store(true, Relaxed);
            LEFT_PRESSED.store(true, Relaxed);
        } else if message == 0x0202 {
            LEFT_DOWN.store(false, Relaxed);
        }
        if let Some((vk, up)) = mouse_hook_button(message, event.data) {
            if handle_button(vk, up, matches_foreground()) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

pub struct Hotkeys {
    stop: Arc<OwnedHandle>,
    threads: Vec<JoinHandle<()>>,
}

type HookProc = extern "system" fn(i32, usize, isize) -> isize;

// Windows delivers low-level hooks on the installing thread. Keep its message
// pump independent from SendInput, process enumeration and macro deadlines.
fn pump(stop: &OwnedHandle, lag: &diagnostics::Peak) {
    const WAIT_MS: u32 = 50;
    let handle = stop.as_raw_handle();
    let mut msg = MSG::default();
    loop {
        let start = Instant::now();
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(1, &handle, WAIT_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        // Only the wait can intentionally consume WAIT_MS. Time spent servicing
        // messages (including forwarded mouse movement) counts in full.
        let waited = start.elapsed();
        match result {
            WAIT_OBJECT_0 => break,
            WAIT_TIMEOUT => {}
            n if n == WAIT_OBJECT_0 + 1 => {
                // PeekMessage also dispatches nonqueued low-level hook calls.
                if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                    if msg.message == WM_QUIT {
                        break;
                    }
                    unsafe { DispatchMessageW(&msg) };
                }
            }
            _ => break,
        }
        lag.record(
            start
                .elapsed()
                .saturating_sub(waited.min(Duration::from_millis(WAIT_MS.into()))),
        );
    }
}

impl Hotkeys {
    pub fn install(bindings: [u32; HOTKEY_COUNT]) -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut hooks = Self {
            stop: Arc::new(unsafe { OwnedHandle::from_raw_handle(event) }),
            threads: Vec::with_capacity(2),
        };
        let held = |vk| usize::from(unsafe { GetAsyncKeyState(vk as i32) } < 0);
        let mut held_mask = 0;
        for (index, (binding, code)) in BINDINGS.iter().zip(bindings).enumerate() {
            binding.store(code as usize, Relaxed);
            if code != 0 {
                held_mask |= held(code) << index;
            }
        }
        PASSED_THROUGH.store(held_mask, Relaxed);
        crate::overlay::SWITCHES.reset_press();
        SPACE_DOWN.store(held(0x20), Relaxed);
        LEFT_PRESSED.store(false, Relaxed);
        LEFT_DOWN.store(held(1) != 0, Relaxed);
        F_DOWN.store(held(VK_F) != 0, Relaxed);
        F_REPEAT.store(false, Relaxed);
        ENABLED.store(0, Relaxed);
        TARGET_PID.store(0, Relaxed);
        CAPTURED.store(0, Relaxed);
        BUTTONS.store(0, Relaxed);
        hooks.spawn(
            "keyboard-hook",
            13,
            keyboard_hook,
            &diagnostics::KEYBOARD_PUMP,
        )?;
        hooks.spawn("mouse-hook", 14, mouse_hook, &diagnostics::MOUSE_PUMP)?;
        Ok(hooks)
    }

    fn spawn(
        &mut self,
        name: &str,
        kind: i32,
        callback: HookProc,
        lag: &'static diagnostics::Peak,
    ) -> io::Result<()> {
        let stop = Arc::clone(&self.stop);
        let (ready, status) = mpsc::channel();
        self.threads
            .push(thread::Builder::new().name(name.into()).spawn(move || {
                // Create the queue before reporting readiness to the worker.
                unsafe { PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, 0) };
                let hook =
                    unsafe { SetWindowsHookExW(kind, callback, GetModuleHandleW(null()), 0) };
                if hook.is_null() {
                    let _ = ready.send(Err(io::Error::last_os_error()));
                    return;
                }
                if ready.send(Ok(())).is_ok() {
                    pump(&stop, lag);
                }
                unsafe { UnhookWindowsHookEx(hook) };
            })?);
        status
            .recv()
            .map_err(|_| io::Error::other("输入监听线程启动失败"))?
    }

    pub fn read(&self, enabled: usize, target_pid: u32) -> io::Result<(usize, usize)> {
        if self.threads.iter().any(JoinHandle::is_finished) {
            return Err(io::Error::other("输入监听线程意外退出，请重新启动热键。"));
        }
        TARGET_PID.store(target_pid as usize, Relaxed);
        ENABLED.store(enabled, Relaxed);
        Ok(read_buttons(
            enabled,
            |vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
        ))
    }

    pub fn suspend(&self) {
        F_REPEAT.store(false, Relaxed);
        TARGET_PID.store(0, Relaxed);
        ENABLED.store(0, Relaxed);
        BUTTONS.store(0, Relaxed);
        LEFT_PRESSED.store(false, Relaxed);
    }

    pub fn f_repeat_press(&self) -> Option<usize> {
        F_REPEAT.load(Relaxed).then(|| F_PRESS_ID.load(Relaxed))
    }

    pub fn f_down(&self) -> bool {
        F_DOWN.load(Relaxed)
            && !BINDINGS.iter().enumerate().any(|(index, binding)| {
                CAPTURED.load(Relaxed) & (1 << index) != 0 && binding.load(Relaxed) == VK_F as usize
            })
    }

    pub fn space_down(&self) -> bool {
        SPACE_DOWN.load(Relaxed) != 0
    }

    pub fn take_left_press(&self) -> bool {
        LEFT_PRESSED.swap(false, Relaxed)
    }

    pub fn left_down(&self) -> bool {
        LEFT_DOWN.load(Relaxed)
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.suspend();
        unsafe { SetEvent(self.stop.as_raw_handle()) };
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        clear_bindings();
    }
}

fn clear_bindings() {
    ENABLED.store(0, Relaxed);
    TARGET_PID.store(0, Relaxed);
    PASSED_THROUGH.store(0, Relaxed);
    CAPTURED.store(0, Relaxed);
    BUTTONS.store(0, Relaxed);
    LEFT_PRESSED.store(false, Relaxed);
    for binding in &BINDINGS {
        binding.store(0, Relaxed);
    }
}

#[cfg(test)]
pub(crate) static INPUT_STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumed_hotkeys_hold_until_release_without_retriggering() {
        let _guard = INPUT_STATE.lock().unwrap();
        for (index, binding) in BINDINGS.iter().enumerate() {
            let bit = 1 << index;
            if bit == crate::macros::DISCARD_ENABLED {
                continue;
            }
            binding.store(71, Relaxed);
            ENABLED.store(bit, Relaxed);
            assert!(handle_button(71, false, true));
            assert_eq!(read_buttons(bit, |_| false), (bit, bit));
            assert!(handle_button(71, false, true));
            assert_eq!(read_buttons(bit, |_| false), (bit, 0));
            assert_eq!(read_buttons(0, |_| false), (0, 0));
            assert!(handle_button(71, false, true));
            assert_eq!(read_buttons(bit, |_| false), (0, 0));
            assert!(handle_button(71, true, false));
            assert!(handle_button(71, false, true));
            assert!(handle_button(71, true, true));
            assert_eq!(read_buttons(bit, |_| false), (0, bit));
            assert_eq!(read_buttons(bit, |_| false), (0, 0));
            clear_bindings();
        }
    }

    #[test]
    fn discard_passes_the_first_g_immediately_and_suppresses_only_repeats_and_redundant_up() {
        let _guard = INPUT_STATE.lock().unwrap();
        let bit = crate::macros::DISCARD_ENABLED;
        let g = crate::discard::VK_G;
        clear_bindings();
        BINDINGS[bit.trailing_zeros() as usize].store(g as usize, Relaxed);
        ENABLED.store(bit, Relaxed);
        for long in [false, true] {
            assert!(!handle_button(g, false, true));
            assert_eq!(read_buttons(bit, |_| true), (bit, bit));
            assert!(handle_button(g, false, true));
            assert_eq!(read_buttons(bit, |_| true), (bit, 0));
            DISCARD_RELEASED.store(long, Relaxed);
            assert_eq!(handle_button(g, true, true), long);
            assert_eq!(read_buttons(bit, |_| false), (0, 0));
        }
        clear_bindings();
    }

    #[test]
    fn hook_watch_refreshes_only_after_consecutive_unanswered_input_samples() {
        let mut watch = HookWatch::new();
        assert!(!watch.observe(10, 5));
        assert!(!watch.observe(11, 5));
        assert!(!watch.observe(12, 5));
        assert!(!watch.observe(12, 5));
        assert!(!watch.observe(13, 5));
        assert!(!watch.observe(14, 6));
        assert!(!watch.observe(15, 6));
        assert!(!watch.observe(16, 6));
        assert!(watch.observe(17, 6));
    }

    #[test]
    fn disabled_features_pass_through_and_existing_presses_keep_their_routing() {
        let _guard = INPUT_STATE.lock().unwrap();
        BINDINGS[0].store(71, Relaxed);
        BINDINGS[1].store(72, Relaxed);
        ENABLED.store(2, Relaxed);
        PASSED_THROUGH.store(0, Relaxed);
        CAPTURED.store(0, Relaxed);
        BUTTONS.store(0, Relaxed);

        assert!(!handle_button(71, false, true));
        assert!(handle_button(72, false, true));
        assert_eq!(read_buttons(2, |_| true), (2, 2));
        ENABLED.store(1, Relaxed);
        assert_eq!(read_buttons(1, |_| true), (0, 0));
        assert!(!handle_button(71, false, true));
        assert!(handle_button(72, false, false));
        assert_eq!(read_buttons(1, |_| true), (0, 0));
        assert!(!handle_button(71, true, true));
        assert!(handle_button(72, true, false));
        assert!(!handle_button(71, false, false));
        assert!(!handle_button(71, false, true));
        assert!(!handle_button(71, true, true));
        assert!(handle_button(71, false, true));
        assert_eq!(read_buttons(1, |_| true), (1, 1));
        assert!(!handle_button(72, false, true));
        clear_bindings();
        BINDINGS[2].store(0x74, Relaxed);
        ENABLED.store(4, Relaxed);
        assert!(!handle_button(0x75, false, true));
        assert!(!handle_button(71, false, true));
        assert!(handle_button(0x74, false, true));
        clear_bindings();
    }

    #[test]
    fn independent_hooks_start_and_stop_without_input() {
        let _guard = INPUT_STATE.lock().unwrap();
        for _ in 0..3 {
            // No active binding, no foreground target and no synthetic inputs.
            let hooks = Hotkeys::install([0; HOTKEY_COUNT]).unwrap();
            assert_eq!(hooks.threads.len(), 2);
            assert_ne!(
                hooks.threads[0].thread().id(),
                hooks.threads[1].thread().id()
            );
            assert_eq!(hooks.read(0, 0).unwrap(), (0, 0));
            drop(hooks);
            assert_eq!(BUTTONS.load(Relaxed), 0);
        }
    }

    #[test]
    fn mouse_pump_processes_messages_while_the_worker_is_idle() {
        use windows_sys::Win32::System::Threading::GetThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        let _guard = INPUT_STATE.lock().unwrap();
        let hooks = Hotkeys::install([0; HOTKEY_COUNT]).unwrap();
        let mouse = &hooks.threads[1];
        let id = unsafe { GetThreadId(mouse.as_raw_handle()) };
        assert_ne!(id, 0);
        assert_ne!(unsafe { PostThreadMessageW(id, WM_QUIT, 0, 0) }, 0);
        // The macro worker doesn't pump messages or read hotkeys during this wait.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !mouse.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(mouse.is_finished());
        assert!(!hooks.threads[0].is_finished());
        assert!(hooks.read(0, 0).is_err());
    }

    #[test]
    fn simultaneous_keyboard_and_mouse_edges_are_consumed_once() {
        let _guard = INPUT_STATE.lock().unwrap();
        BINDINGS[0].store(71, Relaxed);
        BINDINGS[5].store(5, Relaxed);
        ENABLED.store(33, Relaxed);
        thread::scope(|scope| {
            scope.spawn(|| assert!(handle_button(71, false, true)));
            scope.spawn(|| assert!(handle_button(5, false, true)));
        });
        assert_eq!(read_buttons(33, |_| false), (33, 33));
        assert_eq!(read_buttons(33, |_| false), (33, 0));
        assert!(handle_button(5, true, false));
        assert_eq!(read_buttons(33, |_| false), (1, 0));
        assert!(handle_button(71, true, false));
        clear_bindings();
    }

    #[test]
    fn mouse_buttons_match_windows_messages_and_attack_events() {
        for (vk, down, up, data) in [
            (2, 0x0204, 0x0205, 0),
            (4, 0x0207, 0x0208, 0),
            (5, 0x020b, 0x020c, 1),
            (6, 0x020b, 0x020c, 2),
        ] {
            assert_eq!(mouse_hook_button(down, data << 16), Some((vk, false)));
            assert_eq!(mouse_hook_button(up, data << 16), Some((vk, true)));
            let press = unsafe { mouse_button(vk, false).unwrap().data.mouse };
            let release = unsafe { mouse_button(vk, true).unwrap().data.mouse };
            assert_eq!(press.data, data);
            assert_eq!(release.flags, press.flags << 1);
            assert_eq!(press.extra, OWN_INPUT);
        }
        assert_eq!(mouse_hook_button(0x0201, 0), None);
        assert_eq!(mouse_hook_button(0x0202, 0), None);
    }
}
