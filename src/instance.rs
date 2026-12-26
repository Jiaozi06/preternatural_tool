use std::io;
use std::path::Path;
use std::process::{self, Command};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

const RESTART_ARG: &str = "--restart-after-update";

pub fn launch_update(exe: &Path) -> io::Result<()> {
    Command::new(exe)
        .arg(RESTART_ARG)
        .arg(process::id().to_string())
        .spawn()?;
    Ok(())
}

pub fn wait_for_update_exit() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(RESTART_ARG)) {
        return Ok(());
    }
    let pid = args
        .next()
        .and_then(|value| value.to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != 0 && pid != process::id())
        .ok_or_else(|| io::Error::other("旧版进程编号无效"))?;
    wait_for_exit(pid, 30_000)
}

// Wait before opening the single-instance mutex, reading settings or deleting the backup.
fn wait_for_exit(pid: u32, timeout_ms: u32) -> io::Result<()> {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            Ok(()) // The old process exited before we opened its handle.
        } else {
            Err(error)
        };
    }
    let result = match unsafe { WaitForSingleObject(handle, timeout_ms) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::new(io::ErrorKind::TimedOut, "旧版未能及时退出")),
        _ => Err(io::Error::last_os_error()),
    };
    unsafe { CloseHandle(handle) };
    result
}

pub struct Instance(HANDLE);

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        let name = wide("Local\\LvwanMutationToolbox.Instance");
        unsafe {
            SetLastError(0);
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
            let instance = Self(handle);
            if already_exists || other_window() {
                Ok(None)
            } else {
                Ok(Some(instance))
            }
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub fn other_window() -> bool {
    let class = wide("Window Class");
    let title = wide(crate::WINDOW_TITLE);
    let current = unsafe { GetCurrentProcessId() };
    let mut window = null_mut();
    loop {
        window = unsafe { FindWindowExW(null_mut(), window, class.as_ptr(), title.as_ptr()) };
        if window.is_null() {
            return false;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if pid != 0 && pid != current {
            return true;
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn update_waits_for_process_exit_and_handles_already_exited_process() {
        let exe = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/sort.exe");
        let mut old = Command::new(exe)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = old.id();
        assert_eq!(
            wait_for_exit(pid, 0).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        drop(old.stdin.take());
        wait_for_exit(pid, 5000).unwrap();
        assert!(old.wait().unwrap().success());
        drop(old);
        wait_for_exit(pid, 0).unwrap();
    }
}
