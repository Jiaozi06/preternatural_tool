use std::collections::{HashMap, HashSet};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM, STILL_ACTIVE,
};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, ShowWindowAsync, GWL_EXSTYLE,
    SW_RESTORE, WM_CLOSE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

pub struct RunningApp {
    name: String,
    pub path: String,
    pub title: String,
    pid: u32,
    window: HWND,
}

impl RunningApp {
    pub fn activate(&self) -> bool {
        if !self.window_matches() {
            return false;
        }
        unsafe {
            if IsIconic(self.window) != 0 {
                ShowWindowAsync(self.window, SW_RESTORE);
            }
            SetForegroundWindow(self.window) != 0
        }
    }

    pub fn close(&self) -> bool {
        self.window_matches() && unsafe { PostMessageW(self.window, WM_CLOSE, 0, 0) != 0 }
    }

    fn window_matches(&self) -> bool {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(self.window, &mut pid) };
        pid == self.pid
    }
}

pub fn foreground_pid() -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid
}

pub fn same_path(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(path)
}

fn process_path(pid: u32) -> Option<String> {
    open_process(pid).map(|(_, path)| path)
}

fn open_process(pid: u32) -> Option<(OwnedHandle, String)> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut value = vec![0; 32768];
    let mut length = value.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, value.as_mut_ptr(), &mut length) };
    (ok != 0).then(|| (handle, String::from_utf16_lossy(&value[..length as usize])))
}

pub fn find_process_path(executable: &str) -> Option<PathBuf> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut valid = unsafe { Process32FirstW(snapshot, &mut entry) };
    let mut found = None;
    while valid != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(executable) {
            if let Some(path) = process_path(entry.th32ProcessID) {
                found = Some(PathBuf::from(path));
                break;
            }
        }
        valid = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    unsafe { CloseHandle(snapshot) };
    found
}

pub fn running_apps() -> Vec<RunningApp> {
    let mut windows: HashMap<u32, (String, HWND)> = HashMap::new();
    unsafe {
        EnumWindows(
            Some(collect_window),
            (&mut windows as *mut HashMap<u32, (String, HWND)>) as LPARAM,
        )
    };
    let mut apps: Vec<_> = windows
        .into_iter()
        .filter_map(|(pid, (title, window))| {
            let path = process_path(pid)?;
            Some(RunningApp {
                name: name(&path).to_owned(),
                path,
                title,
                pid,
                window,
            })
        })
        .collect();
    apps.sort_unstable_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    let mut paths = HashSet::new();
    apps.retain(|app| paths.insert(app.path.to_ascii_lowercase()));
    apps
}

unsafe extern "system" fn collect_window(window: HWND, data: LPARAM) -> i32 {
    if IsWindowVisible(window) == 0 {
        return 1;
    }
    let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
    if style & WS_EX_TOOLWINDOW != 0 && style & WS_EX_APPWINDOW == 0 {
        return 1;
    }
    let mut cloaked: u32 = 0;
    DwmGetWindowAttribute(
        window,
        DWMWA_CLOAKED as u32,
        (&mut cloaked as *mut u32).cast(),
        4,
    );
    if cloaked != 0 {
        return 1;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(window, &mut pid);
    if pid == 0 || pid == GetCurrentProcessId() {
        return 1;
    }
    let mut title = [0; 512];
    let length = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
    if length > 0 {
        let windows = &mut *(data as *mut HashMap<u32, (String, HWND)>);
        windows
            .entry(pid)
            .or_insert_with(|| (String::from_utf16_lossy(&title[..length as usize]), window));
    }
    1
}

pub struct ForegroundTarget {
    path: String,
    last_pid: u32,
    retry_at: Option<Instant>,
    attached: Option<(u32, OwnedHandle)>,
    check_exit_at: Instant,
    generation: u64,
}

impl ForegroundTarget {
    pub fn new(path: String) -> Self {
        Self {
            path,
            last_pid: 0,
            retry_at: None,
            attached: None,
            check_exit_at: Instant::now(),
            generation: 0,
        }
    }

    pub fn matching_pid(&mut self) -> u32 {
        self.poll(foreground_pid(), Instant::now(), open_process)
    }

    pub fn session(&self) -> Option<u64> {
        self.attached.as_ref().map(|_| self.generation)
    }

    pub fn alive(&self) -> bool {
        self.attached.as_ref().is_some_and(|(_, handle)| {
            let mut exit = 0;
            unsafe {
                GetExitCodeProcess(handle.as_raw_handle(), &mut exit) != 0
                    && exit == STILL_ACTIVE as u32
            }
        })
    }

    fn poll(
        &mut self,
        pid: u32,
        now: Instant,
        resolve: impl FnOnce(u32) -> Option<(OwnedHandle, String)>,
    ) -> u32 {
        const RETRY: Duration = Duration::from_millis(250);
        // Keep the verified process across Alt+Tab, but check for its exit even
        // while another app has focus. A new process needs a fresh input session.
        if self.attached.is_some() && (now >= self.check_exit_at || self.last_pid != pid) {
            self.check_exit_at = now + RETRY;
            if !self.alive() {
                self.attached = None;
                self.last_pid = 0;
                self.retry_at = None;
            }
        }
        if self.last_pid != pid {
            self.last_pid = pid;
            self.retry_at = None;
        }
        if pid == 0 {
            return 0;
        }
        if self
            .attached
            .as_ref()
            .is_some_and(|(bound, _)| *bound == pid)
        {
            return pid;
        }
        if self.retry_at.is_some_and(|due| now < due) {
            return 0;
        }
        let Some((handle, path)) = resolve(pid) else {
            // A foreground window may exist before its image path is readable.
            self.retry_at = Some(now + RETRY);
            return 0;
        };
        if !same_path(&self.path, &path)
            && (self.attached.is_some()
                || !crate::game_install::same_launcher_game(&self.path, &path))
        {
            self.retry_at = Some(now + Duration::from_secs(3));
            return 0;
        }
        self.attached = Some((pid, handle));
        self.check_exit_at = now + RETRY;
        self.generation = self.generation.wrapping_add(1);
        pid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicUsize;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn path_query_retries_without_refocusing_and_alt_tab_keeps_the_session() {
        let pid = std::process::id();
        let mut target = ForegroundTarget::new(process_path(pid).unwrap());
        let now = Instant::now();
        assert_eq!(target.poll(pid, now, |_| None), 0);
        assert_eq!(target.poll(pid, now, |_| panic!("retry too early")), 0);
        let later = now + Duration::from_millis(300);
        assert_eq!(target.poll(pid, later, open_process), pid);
        let session = target.session().unwrap();
        assert_eq!(target.poll(0, later, open_process), 0);
        assert_eq!(
            target.poll(pid, later, |_| panic!("target still alive")),
            pid
        );
        assert_eq!(target.session(), Some(session));
    }

    #[test]
    fn process_relaunch_recreates_input_session_without_game_or_user_input() {
        let _guard = crate::windows::INPUT_STATE.lock().unwrap();
        let exe = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/sort.exe");
        let mut settings = crate::App::new(&eframe::egui::Context::default())
            .settings()
            .unwrap();
        settings.target_path = exe.to_string_lossy().replace('/', "\\");
        let mut focus = ForegroundTarget::new(settings.target_path.clone());
        let disabled = AtomicUsize::new(0);
        let cooldown = AtomicUsize::new(0);
        // Each hidden process waits for EOF. Feed its real PID to the foreground
        // probe without stealing desktop focus or enabling any macro.
        for generation in 1..=2 {
            let mut child = Command::new(&exe)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            assert_eq!(
                focus.poll(child.id(), Instant::now(), open_process),
                child.id()
            );
            assert_eq!(focus.session(), Some(generation));
            assert!(focus.alive());
            let deadline = Instant::now() + Duration::from_secs(3);
            let result = crate::macros::run(
                &settings,
                &mut focus,
                || Instant::now() >= deadline,
                &disabled,
                &cooldown,
                || {
                    drop(child.stdin.take());
                },
            )
            .unwrap();
            assert!(child.wait().unwrap().success());
            assert!(matches!(result, crate::macros::RunExit::RefreshHooks));
            assert!(focus.session().is_none());
            assert_eq!(
                focus.poll(std::process::id(), Instant::now(), open_process),
                0
            );
        }
    }
}
