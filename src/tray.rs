use std::cell::{Cell, RefCell};
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::{Shell::*, WindowsAndMessaging::*};

const TRAY_CALLBACK: u32 = WM_APP + 1;
const UPDATE_READY: u32 = WM_APP + 2;
const RESTORE: u32 = 1;
const EXIT: u32 = 2;
const STOP: u32 = 3;
const CHECK_UPDATE: u32 = 4;

pub struct Tray(Box<TrayState>);

struct TrayState {
    window: Cell<HWND>,
    icon: HICON,
    visible: Cell<bool>,
    taskbar_created: u32,
    exiting: Cell<bool>,
    power_epoch: Arc<AtomicUsize>,
    worker_stop: RefCell<Option<Arc<AtomicBool>>>,
    stop_requested: Cell<bool>,
    check_update_requested: Cell<bool>,
    context: eframe::egui::Context,
}

impl Tray {
    pub fn install(
        window: HWND,
        power_epoch: Arc<AtomicUsize>,
        context: eframe::egui::Context,
    ) -> io::Result<Self> {
        let taskbar_created = wide("TaskbarCreated");
        let state = Box::new(TrayState {
            window: Cell::new(window),
            // MAKEINTRESOURCEW(1) identifies the icon compiled by winresource.
            icon: unsafe { LoadIconW(GetModuleHandleW(null()), std::ptr::without_provenance(1)) },
            visible: Cell::new(false),
            taskbar_created: unsafe { RegisterWindowMessageW(taskbar_created.as_ptr()) },
            exiting: Cell::new(false),
            power_epoch,
            worker_stop: RefCell::new(None),
            stop_requested: Cell::new(false),
            check_update_requested: Cell::new(false),
            context,
        });
        if state.icon.is_null() {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            ChangeWindowMessageFilterEx(window, TRAY_CALLBACK, MSGFLT_ALLOW, null_mut());
            if state.taskbar_created != 0 {
                ChangeWindowMessageFilterEx(
                    window,
                    state.taskbar_created,
                    MSGFLT_ALLOW,
                    null_mut(),
                );
            }
            if SetWindowSubclass(
                window,
                Some(window_message),
                1,
                (&*state as *const TrayState) as usize,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        state.ensure_icon();
        Ok(Self(state))
    }

    pub fn set_worker_stop(&self, stop: Option<Arc<AtomicBool>>) {
        *self.0.worker_stop.borrow_mut() = stop;
    }

    pub fn take_stop_request(&self) -> bool {
        self.0.stop_requested.replace(false)
    }

    pub fn take_update_request(&self) -> bool {
        self.0.check_update_requested.replace(false)
    }

    pub fn hide(&self) -> bool {
        self.0.hide()
    }

    pub fn update_notifier(&self) -> impl FnOnce() + Send + 'static {
        let window = self.0.window.get() as usize;
        move || unsafe {
            PostMessageW(window as HWND, UPDATE_READY, 0, 0);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.0.detach();
    }
}

impl TrayState {
    fn data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window.get(),
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY_CALLBACK,
            hIcon: self.icon,
            ..Default::default()
        };
        for (slot, value) in data
            .szTip
            .iter_mut()
            .zip(crate::WINDOW_TITLE.encode_utf16())
        {
            *slot = value;
        }
        data
    }

    fn remove_icon(&self) {
        if self.visible.replace(false) {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) };
        }
    }

    fn detach(&self) {
        self.remove_icon();
        let window = self.window.replace(null_mut());
        if !window.is_null() {
            unsafe { RemoveWindowSubclass(window, Some(window_message), 1) };
        }
    }

    fn ensure_icon(&self) -> bool {
        if !self.visible.get() {
            if unsafe { Shell_NotifyIconW(NIM_ADD, &self.data()) } == 0 {
                return false;
            }
            self.visible.set(true);
        }
        true
    }

    fn hide(&self) -> bool {
        if !self.ensure_icon() {
            return false;
        }
        unsafe { ShowWindow(self.window.get(), SW_HIDE) };
        true
    }

    fn restore(&self) {
        let window = self.window.get();
        if window.is_null() {
            return;
        }
        unsafe {
            ShowWindow(
                window,
                if IsIconic(window) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            SetForegroundWindow(window);
        }
    }

    fn menu(&self) {
        let window = self.window.get();
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let mut position = POINT::default();
        unsafe {
            AppendMenuW(
                menu,
                MF_STRING,
                RESTORE as usize,
                wide("打开主界面").as_ptr(),
            );
            AppendMenuW(
                menu,
                MF_STRING,
                STOP as usize,
                wide("停止全部动作").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(
                menu,
                MF_STRING,
                CHECK_UPDATE as usize,
                wide("检查更新").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, EXIT as usize, wide("退出工具箱").as_ptr());
            GetCursorPos(&mut position);
            SetForegroundWindow(window);
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                position.x,
                position.y,
                0,
                window,
                null(),
            );
            DestroyMenu(menu);
            match command as u32 {
                RESTORE => self.restore(),
                STOP => {
                    if let Some(stop) = self.worker_stop.borrow().as_ref() {
                        stop.store(true, Relaxed);
                    }
                    self.stop_requested.set(true);
                    self.context.request_repaint();
                }
                CHECK_UPDATE => {
                    self.check_update_requested.set(true);
                    self.restore();
                    self.context.request_repaint();
                }
                EXIT => {
                    self.exit();
                }
                _ => {}
            }
            PostMessageW(window, WM_NULL, 0, 0);
        }
    }

    fn exit(&self) {
        let window = self.window.get();
        if window.is_null() || self.exiting.replace(true) {
            return;
        }
        unsafe {
            // eframe handles the close request during a redraw. A hidden
            // window must become drawable before it can finish shutting down.
            if IsWindowVisible(window) == 0 {
                ShowWindow(window, SW_SHOWNA);
            }
            if PostMessageW(window, WM_CLOSE, 0, 0) == 0 {
                self.exiting.set(false);
                return;
            }
        }
        self.context.request_repaint();
    }
}

unsafe extern "system" fn window_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    state: usize,
) -> LRESULT {
    let state = &*(state as *const TrayState);
    match message {
        WM_NCHITTEST => {
            if let Some(edge) = resize_edge(window, lparam) {
                return edge as LRESULT;
            }
        }
        WM_POWERBROADCAST if wparam == PBT_APMSUSPEND as usize => {
            state.power_epoch.fetch_or(1, Relaxed);
            return 1;
        }
        WM_POWERBROADCAST if wparam == PBT_APMRESUMEAUTOMATIC as usize => {
            // Odd epochs are suspended, even epochs accept input.
            let epoch = state.power_epoch.load(Relaxed);
            state
                .power_epoch
                .store((epoch | 1).wrapping_add(1), Relaxed);
            return 1;
        }
        UPDATE_READY => {
            // A hidden or minimized viewport may not poll the download channel.
            if IsIconic(window) != 0 {
                ShowWindow(window, SW_SHOWNOACTIVATE);
            } else if IsWindowVisible(window) == 0 {
                ShowWindow(window, SW_SHOWNA);
            }
            state.context.request_repaint();
            return 0;
        }
        TRAY_CALLBACK => {
            if state.exiting.get() {
                return 0;
            }
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => state.restore(),
                WM_RBUTTONUP => state.menu(),
                _ => {}
            }
            return 0;
        }
        WM_NCDESTROY => state.detach(),
        message if state.taskbar_created != 0 && message == state.taskbar_created => {
            state.visible.set(false);
            if !state.ensure_icon() && IsWindowVisible(window) == 0 {
                state.restore();
            }
        }
        _ => {}
    }
    DefSubclassProc(window, message, wparam, lparam)
}

fn resize_edge(window: HWND, position: LPARAM) -> Option<u32> {
    let mut rect = RECT::default();
    if unsafe { IsZoomed(window) != 0 || GetWindowRect(window, &mut rect) == 0 } {
        return None;
    }
    let x = position as i16 as i32;
    let y = (position >> 16) as i16 as i32;
    let border = (6 * unsafe { GetDpiForWindow(window) }.max(96) / 96) as i32;
    let horizontal = if x < rect.left + border {
        -1
    } else if x >= rect.right - border {
        1
    } else {
        0
    };
    let vertical = if y < rect.top + border {
        -1
    } else if y >= rect.bottom - border {
        1
    } else {
        0
    };
    Some(match (horizontal, vertical) {
        (-1, -1) => HTTOPLEFT,
        (1, -1) => HTTOPRIGHT,
        (-1, 1) => HTBOTTOMLEFT,
        (1, 1) => HTBOTTOMRIGHT,
        (-1, 0) => HTLEFT,
        (1, 0) => HTRIGHT,
        (0, -1) => HTTOP,
        (0, 1) => HTBOTTOM,
        _ => return None,
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
