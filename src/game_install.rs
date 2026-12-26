use crate::{multi_instance::validate_directory, processes};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use std::{env, io, thread};
use winapi::um::combaseapi::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use winapi::um::objbase::COINIT_APARTMENTTHREADED;
use winapi::um::shobjidl::{
    IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
};
use winapi::um::shobjidl_core::{FileOpenDialog, SIGDN_FILESYSPATH};
use winapi::um::shtypes::COMDLG_FILTERSPEC;
use winapi::{Class, Interface};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

pub const GAME_EXE: &str = "preternatural.exe";

// The launcher can switch between its base folder and a versioned build.
// Do not follow another install, a renamed multi-instance EXE or a title match.
pub fn same_launcher_game(selected: &str, candidate: &str) -> bool {
    fn launcher(exe: &Path) -> Option<&Path> {
        if !exe.file_name()?.to_str()?.eq_ignore_ascii_case(GAME_EXE) {
            return None;
        }
        let directory = exe.parent()?;
        let folder = directory.file_name()?.to_str()?.to_ascii_lowercase();
        if folder != "preternatural"
            && !folder
                .strip_prefix("preternatural_")
                .is_some_and(|version| {
                    version
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
                })
        {
            return None;
        }
        directory.parent()
    }
    let candidate = Path::new(candidate);
    let (Some(left), Some(right)) = (launcher(Path::new(selected)), launcher(candidate)) else {
        return false;
    };
    processes::same_path(&left.to_string_lossy(), &right.to_string_lossy())
        && right.join("FightLauncher").is_dir()
        && candidate
            .parent()
            .is_some_and(|dir| validate_directory(dir).is_ok())
}
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\超自然行动组";
const REGISTRY_VIEWS: [u32; 2] = [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY];

pub struct DetectedInstall {
    pub directory: PathBuf,
    pub source: &'static str,
}

pub fn running_directory() -> Option<PathBuf> {
    game_directory(&processes::find_process_path(GAME_EXE)?)
}

pub fn observe_running_directory(
    remembered: Arc<Mutex<Option<PathBuf>>>,
    ctx: eframe::egui::Context,
) -> io::Result<mpsc::Sender<()>> {
    let (stop, stopped) = mpsc::channel();
    thread::Builder::new()
        .name("game-directory".into())
        .spawn(move || loop {
            if let Some(path) = running_directory() {
                let mut current = remembered.lock().unwrap();
                if current.as_ref() != Some(&path) {
                    *current = Some(path);
                    drop(current);
                    ctx.request_repaint();
                }
            }
            if stopped.recv_timeout(Duration::from_secs(3)) != Err(mpsc::RecvTimeoutError::Timeout)
            {
                break;
            }
        })?;
    Ok(stop)
}

pub fn detect_offline() -> Option<DetectedInstall> {
    let (directory, source) = if let Some(directory) = registered_install() {
        (directory, "Windows 安装登记")
    } else {
        (common_install()?, "常见安装目录")
    };
    Some(DetectedInstall { directory, source })
}

pub fn game_directory(executable: &Path) -> Option<PathBuf> {
    normalize_game_directory(executable.parent()?).ok()
}

pub fn normalize_game_directory(directory: &Path) -> io::Result<PathBuf> {
    validate_directory(directory)?;
    normalized_path(directory)
}

pub fn effective_directory<'a>(
    custom: Option<&'a Path>,
    remembered: Option<&'a Path>,
    detected: Option<&'a DetectedInstall>,
    selected_process: &'a str,
) -> Option<(&'a Path, &'static str)> {
    if let Some(directory) = custom.filter(|path| validate_directory(path).is_ok()) {
        return Some((directory, "自定义路径"));
    }
    if let Some(directory) = remembered.filter(|path| validate_directory(path).is_ok()) {
        return Some((directory, "从游戏进程自动记录"));
    }
    if let Some(install) = detected.filter(|item| validate_directory(&item.directory).is_ok()) {
        return Some((&install.directory, install.source));
    }
    let directory = Path::new(selected_process).parent()?;
    validate_directory(directory).ok()?;
    Some((directory, "已选择的运行进程"))
}

fn normalized_path(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    // Use normal drive paths where possible so the path is also usable in Explorer.
    if let Some(drive_path) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        if drive_path.as_bytes().get(1..3) == Some(b":\\")
            && drive_path.encode_utf16().count() < 248
        {
            return Ok(PathBuf::from(drive_path));
        }
    }
    Ok(path)
}

fn registry_string(hive: HKEY, key: &str, name: &str, view: u32) -> Option<OsString> {
    let key = wide(key);
    let name = wide(name);
    let flags = view | RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut bytes = 0;
    let get = |buffer, size| unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            name.as_ptr(),
            flags,
            null_mut(),
            buffer,
            size,
        )
    };
    if get(null_mut(), &mut bytes) != 0 || !(2..=65536).contains(&bytes) {
        return None;
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    let status = get(buffer.as_mut_ptr().cast(), &mut bytes);
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0)?;
    (end > 0).then(|| OsString::from_wide(&buffer[..end]))
}

fn registered_install() -> Option<PathBuf> {
    [
        (HKEY_CURRENT_USER, 0),
        (HKEY_LOCAL_MACHINE, REGISTRY_VIEWS[0]),
        (HKEY_LOCAL_MACHINE, REGISTRY_VIEWS[1]),
    ]
    .into_iter()
    .find_map(|(hive, view)| {
        registry_string(hive, UNINSTALL_KEY, "InstallLocation", view)
            .and_then(|location| normalize_game_directory(Path::new(&location)).ok())
            .or_else(|| {
                let icon = registry_string(hive, UNINSTALL_KEY, "DisplayIcon", view)?;
                let icon = icon.to_str()?.trim();
                let path = if let Some(quoted) = icon.strip_prefix('"') {
                    quoted.split_once('"')?.0
                } else {
                    icon.split(',').next()?.trim()
                };
                game_directory(Path::new(path))
            })
    })
}

fn common_install() -> Option<PathBuf> {
    const DRIVE_FIXED: u32 = 3;
    let fixed_drives = unsafe { GetLogicalDrives() };
    let drive_roots = (b'A'..=b'Z').filter_map(|letter| {
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        (fixed_drives & (1 << (letter - b'A')) != 0
            && unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED)
            .then(|| PathBuf::from(OsString::from_wide(&root[..3])))
    });
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env::var_os)
        .map(PathBuf::from)
        .chain(drive_roots)
        .flat_map(|root| ["preternatural", "超自然行动组"].map(|name| root.join(name)))
        .find_map(|path| normalize_game_directory(&path).ok())
}

pub fn choose_folder() -> io::Result<Option<PathBuf>> {
    choose_path(None)
}

pub fn choose_png() -> io::Result<Option<PathBuf>> {
    choose_path(Some(("PNG 准心图片", "*.png")))
}

fn choose_path(filter: Option<(&str, &str)>) -> io::Result<Option<PathBuf>> {
    unsafe {
        check_com(CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED))?;
        let result = path_dialog(filter);
        CoUninitialize();
        result
    }
}

unsafe fn path_dialog(filter: Option<(&str, &str)>) -> io::Result<Option<PathBuf>> {
    const CANCELLED: i32 = 0x800704c7u32 as i32;
    let mut dialog: *mut IFileOpenDialog = null_mut();
    check_com(CoCreateInstance(
        &FileOpenDialog::uuidof(),
        null_mut(),
        1,
        &IFileOpenDialog::uuidof(),
        (&mut dialog as *mut *mut IFileOpenDialog).cast(),
    ))?;
    let dialog = &*dialog;
    let result = (|| {
        let mut options = 0;
        check_com(dialog.GetOptions(&mut options))?;
        options |= FOS_FORCEFILESYSTEM;
        if let Some((name, pattern)) = filter {
            let name = wide(name);
            let spec = wide(pattern);
            let types = COMDLG_FILTERSPEC {
                pszName: name.as_ptr(),
                pszSpec: spec.as_ptr(),
            };
            check_com(dialog.SetOptions(options | FOS_FILEMUSTEXIST))?;
            check_com(dialog.SetFileTypes(1, &types))?;
            check_com(dialog.SetTitle(wide("选择 PNG 准心图片").as_ptr()))?;
        } else {
            check_com(dialog.SetOptions(options | FOS_PICKFOLDERS))?;
            check_com(dialog.SetTitle(wide("选择《超自然行动组》安装目录").as_ptr()))?;
        }
        let status = dialog.Show(GetActiveWindow().cast());
        if status == CANCELLED {
            return Ok(None);
        }
        check_com(status)?;
        let mut item = null_mut();
        check_com(dialog.GetResult(&mut item))?;
        let mut path = null_mut();
        let status = (*item).GetDisplayName(SIGDN_FILESYSPATH, &mut path);
        (*item).Release();
        check_com(status)?;
        let mut length = 0;
        while *path.add(length) != 0 {
            length += 1;
        }
        let file = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(
            path, length,
        )));
        CoTaskMemFree(path.cast());
        Ok(Some(file))
    })();
    dialog.Release();
    result
}

fn check_com(status: i32) -> io::Result<()> {
    if status < 0 {
        Err(io::Error::other(format!("HRESULT 0x{:08X}", status as u32)))
    } else {
        Ok(())
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct InstallFixture(PathBuf);

    impl InstallFixture {
        fn new(directory: PathBuf) -> Self {
            fs::create_dir_all(directory.join("preternatural_Data")).unwrap();
            fs::write(directory.join(GAME_EXE), "").unwrap();
            Self(directory)
        }
    }

    impl Drop for InstallFixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.0.join(GAME_EXE));
            let _ = fs::remove_dir(self.0.join("preternatural_Data"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn launcher_reconnect_is_limited_to_the_same_install_and_main_executable() {
        let root = env::temp_dir().join(format!(
            "lvwan-reconnect-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let selected = root.join("preternatural_1.34").join(GAME_EXE);
        let base = InstallFixture::new(root.join("preternatural"));
        let candidate = base.0.join(GAME_EXE);
        let matches = |from: &Path, to: &Path| {
            same_launcher_game(from.to_str().unwrap(), to.to_str().unwrap())
        };
        assert!(!matches(&selected, &candidate));
        fs::create_dir(root.join("FightLauncher")).unwrap();
        assert!(matches(&selected, &candidate));
        assert!(!matches(
            &selected.with_file_name("1_preternatural.exe"),
            &candidate
        ));
        assert!(!matches(
            &selected,
            &candidate.with_file_name("2_preternatural.exe")
        ));
        assert!(!matches(
            &root.join("other/preternatural_1.34").join(GAME_EXE),
            &candidate
        ));
        assert!(!matches(
            &root.join("preternatural_backup").join(GAME_EXE),
            &candidate
        ));
        drop(base);
        fs::remove_dir(root.join("FightLauncher")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn custom_game_directory_overrides_detection_until_cleared_or_invalid() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let prefix = format!("lvwan-game-install-{}-{nonce}", std::process::id());
        let automatic = InstallFixture::new(env::temp_dir().join(format!("{prefix}-automatic")));
        let manual = InstallFixture::new(env::temp_dir().join(format!("{prefix}-manual")));
        let install = DetectedInstall {
            directory: game_directory(&automatic.0.join(GAME_EXE)).unwrap(),
            source: "运行中的游戏",
        };
        let custom = normalize_game_directory(&manual.0).unwrap();
        assert_eq!(
            effective_directory(Some(&custom), Some(&install.directory), Some(&install), ""),
            Some((custom.as_path(), "自定义路径"))
        );
        assert_eq!(
            effective_directory(None, Some(&install.directory), Some(&install), ""),
            Some((install.directory.as_path(), "从游戏进程自动记录"))
        );
        drop(manual);
        assert!(normalize_game_directory(&custom).is_err());
        assert_eq!(
            effective_directory(Some(&custom), None, Some(&install), ""),
            Some((install.directory.as_path(), install.source))
        );
    }
}
