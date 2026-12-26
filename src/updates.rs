use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, FILE_SHARE_READ, VS_FIXEDFILEINFO,
};

const API_PATH: &str = "/Jiaozi06/preternatural_tool/main/update.json";
const MIRROR_PATH: &str =
    "/https://raw.githubusercontent.com/Jiaozi06/preternatural_tool/main/update.json";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const USER_AGENT: &str = concat!("LvwanMutationToolbox/", env!("CARGO_PKG_VERSION"));

#[derive(serde::Deserialize, Clone)]
pub struct OnlineManifest {
    pub version: String,
    pub release_url: String,
    pub download_url: String,
    pub mirror_download_url: String,
    #[serde(default)]
    pub sha256: String,
    pub changelog: Vec<String>,
}

struct Handle(*mut c_void);

impl Handle {
    fn from_raw(raw: *mut c_void, label: &str) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::other(format!(
                "{label}：{}",
                io::Error::last_os_error()
            )))
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub fn fetch_manifest(mirror: bool) -> Result<OnlineManifest, String> {
    request_manifest(mirror).map_err(|error| error.to_string())
}

fn release_source(url: &str, version: &str) -> Result<(&'static str, String), String> {
    let version_is_safe = !version.is_empty()
        && version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
    if !version_is_safe || !is_newer(version, env!("CARGO_PKG_VERSION")) {
        return Err("更新版本号格式无效".into());
    }
    let path = format!(
        "/Jiaozi06/preternatural_tool/releases/download/v{version}/LvwanToolbox-v{version}.exe"
    );
    let official = format!("https://github.com{path}");
    if url == official {
        Ok(("github.com", path))
    } else if url == format!("https://gh-proxy.com/{official}") {
        Ok(("gh-proxy.com", format!("/{official}")))
    } else {
        Err("更新地址与工具箱的发行版本不匹配".into())
    }
}

fn verify_sha256(body: &[u8], expected: &str) -> Result<(), String> {
    use std::fmt::Write;
    let mut hash = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            body.as_ptr(),
            body.len() as u32,
            hash.as_mut_ptr(),
            hash.len() as u32,
        )
    };
    if status < 0 {
        return Err("无法计算更新文件的 SHA-256".into());
    }
    let mut hex = String::with_capacity(64);
    for byte in hash {
        write!(hex, "{byte:02x}").unwrap();
    }
    if !hex.eq_ignore_ascii_case(expected) {
        return Err("更新文件与官方 SHA-256 不匹配，已取消更新。".into());
    }
    Ok(())
}

pub struct InstalledUpdate {
    pub path: PathBuf,
    _lock: fs::File,
}

// Keep the verified file read-only and non-replaceable until CreateProcess returns.
fn lock_installed(path: PathBuf, body: &[u8]) -> io::Result<InstalledUpdate> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    let mut buffer = [0u8; 16384];
    if file.metadata()?.len() != body.len() as u64 {
        return Err(io::Error::other("文件大小已改变"));
    }
    for chunk in body.chunks(buffer.len()) {
        let part = &mut buffer[..chunk.len()];
        file.read_exact(part)?;
        if part != chunk {
            return Err(io::Error::other("文件内容已改变"));
        }
    }
    Ok(InstalledUpdate { path, _lock: file })
}

pub fn download_update(manifest: &OnlineManifest, mirror: bool) -> Result<InstalledUpdate, String> {
    let version = &manifest.version;
    let url = if mirror {
        &manifest.mirror_download_url
    } else {
        &manifest.download_url
    };
    let (host, path) = release_source(url, version)?;
    // A mirror must not be able to supply both an elevated executable and its trusted digest.
    let expected = if mirror || host != "github.com" {
        let official = fetch_manifest(false)
            .map_err(|error| format!("无法获取官方校验值，请稍后重试。{error}"))?;
        if official.version != *version || official.sha256.is_empty() {
            return Err("镜像版本与官方校验信息不同步，请切换到官方源重试。".into());
        }
        official.sha256
    } else {
        manifest.sha256.clone()
    };
    let body = request_download(host, &path).map_err(|error| error.to_string())?;
    if body.len() < 2 || body.len() > 150 * 1024 * 1024 || body[..2] != *b"MZ" {
        return Err("下载内容不是有效的 Windows 程序".into());
    }
    if !expected.is_empty() {
        verify_sha256(&body, &expected)?;
    }
    let current = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("无法定位当前程序：{error}"))?;
    let temporary = current.with_extension(format!("lvwan-{}.download", std::process::id()));
    let mut staged = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("无法创建更新临时文件：{error}"))?;
    let written = staged.write_all(&body).and_then(|()| staged.sync_all());
    drop(staged);
    let result = written
        .map_err(|error| format!("保存更新文件失败：{error}"))
        .and_then(|()| {
            if toolbox_version(&temporary).as_ref() != Some(version) {
                return Err("下载文件的产品或版本信息不匹配。".into());
            }
            replace_executable(&temporary, &current)
        });
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    lock_installed(current, &body)
        .map_err(|error| format!("无法确认安装文件，已取消自动重启：{error}"))
}

fn previous_executable(current: &Path) -> PathBuf {
    current.with_extension("exe.lvwan-previous")
}

fn replace_executable(staged: &Path, current: &Path) -> Result<(), String> {
    if fs::rename(staged, current).is_ok() {
        return Ok(());
    }
    let previous = previous_executable(current);
    match fs::symlink_metadata(&previous) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => return Err("上次更新的旧文件仍在，请完全退出并重新打开工具箱后再试。".into()),
        Err(error) => return Err(format!("无法检查上次更新的旧文件：{error}")),
    }
    fs::rename(current, &previous).map_err(|error| format!("无法移开当前 EXE：{error}"))?;
    match fs::rename(staged, current) {
        Ok(()) => Ok(()),
        Err(error) => match fs::rename(&previous, current) {
            Ok(()) => Err(format!("无法替换 EXE，已恢复原文件：{error}")),
            Err(rollback) => Err(format!(
                "无法替换 EXE：{error}。恢复失败：{rollback}。旧文件仍在 {}。",
                previous.display()
            )),
        },
    }
}

pub fn cleanup_replacement_backup() {
    if let Ok(current) = std::env::current_exe().and_then(|path| path.canonicalize()) {
        let previous = previous_executable(&current);
        if older_toolbox(&previous, env!("CARGO_PKG_VERSION")) {
            let _ = fs::remove_file(previous);
        }
    }
}

pub fn old_executables() -> io::Result<Vec<PathBuf>> {
    let current = std::env::current_exe()?.canonicalize()?;
    let folder = current
        .parent()
        .ok_or_else(|| io::Error::other("无法定位程序目录"))?;
    let mut old = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if old_executable_in(&path, &current) {
            old.push(path);
        }
    }
    old.sort();
    Ok(old)
}

pub fn remove_old_executable(path: &Path) -> io::Result<()> {
    let current = std::env::current_exe()?.canonicalize()?;
    if path.parent() != current.parent() || !old_executable_in(path, &current) {
        return Err(io::Error::other("文件已变化或不是可清理的旧版。"));
    }
    fs::remove_file(path)
}

fn old_executable_in(path: &Path, current: &Path) -> bool {
    if path == current {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(filename_version) = name
        .strip_prefix("LvwanToolbox-v")
        .or_else(|| name.strip_prefix("绿玩变异工具箱 v"))
        .and_then(|name| name.strip_suffix(".exe"))
    else {
        return false;
    };
    filename_version.split('.').count() >= 2
        && filename_version
            .split('.')
            .all(|part| part.parse::<u16>().is_ok())
        && older_toolbox(path, env!("CARGO_PKG_VERSION"))
}

fn older_toolbox(path: &Path, current_version: &str) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.file_attributes() & 0x400 == 0)
        && toolbox_version(path).is_some_and(|version| is_newer(current_version, &version))
}

fn toolbox_version(path: &Path) -> Option<String> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut ignored = 0;
    let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), &mut ignored) };
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let mut bytes = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
    let block = bytes.as_mut_ptr().cast();
    if unsafe { GetFileVersionInfoW(name.as_ptr(), 0, size, block) } == 0 {
        return None;
    }
    let query = |key: &str| {
        let mut value = null_mut();
        let mut len = 0;
        let ok = unsafe { VerQueryValueW(block, wide(key).as_ptr(), &mut value, &mut len) };
        (ok != 0 && !value.is_null()).then_some((value, len as usize))
    };
    let (translation, len) = query(r"\VarFileInfo\Translation")?;
    if len < 4 {
        return None;
    }
    let translation = unsafe { translation.cast::<[u16; 2]>().read_unaligned() };
    let (product, len) = query(&format!(
        r"\StringFileInfo\{:04x}{:04x}\ProductName",
        translation[0], translation[1]
    ))?;
    let product =
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(product.cast::<u16>(), len) });
    if !product.starts_with("绿玩变异工具箱 v") || !product.contains("Jiaozi") {
        return None;
    }
    let (fixed, len) = query(r"\")?;
    if len < size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let fixed = unsafe { fixed.cast::<VS_FIXEDFILEINFO>().read_unaligned() };
    Some(format!(
        "{}.{}.{}",
        fixed.dwFileVersionMS >> 16,
        fixed.dwFileVersionMS & 0xffff,
        fixed.dwFileVersionLS >> 16
    ))
}

fn request_download(host: &str, path: &str) -> io::Result<Vec<u8>> {
    let agent = wide(USER_AGENT);
    let host = wide(host);
    let verb = wide("GET");
    let path = wide(path);
    let version = wide("HTTP/1.1");
    unsafe {
        let session = Handle::from_raw(
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            ),
            "初始化下载失败",
        )?;
        WinHttpSetTimeouts(session.0, 5000, 10000, 15000, 15000);
        let connection = Handle::from_raw(
            WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0),
            "连接下载源失败",
        )?;
        let request = Handle::from_raw(
            WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                version.as_ptr(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ),
            "创建下载请求失败",
        )?;
        if WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0
        {
            return Err(io::Error::other(format!(
                "获取更新文件失败：{}",
                io::Error::last_os_error()
            )));
        }
        let mut status = 0u32;
        let mut status_bytes = size_of::<u32>() as u32;
        let mut header_index = 0;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_bytes,
            &mut header_index,
        ) == 0
        {
            return Err(io::Error::other("无法读取下载响应状态"));
        }
        if status != 200 {
            return Err(io::Error::other(format!("下载源返回 HTTP {status}")));
        }
        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err(io::Error::other("读取更新文件大小失败"));
            }
            if available == 0 {
                break;
            }
            if body.len() + available as usize > 150 * 1024 * 1024 {
                return Err(io::Error::other("更新文件超过 150 MB"));
            }
            let mut chunk = vec![0; available as usize];
            let mut read = 0u32;
            if WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), available, &mut read) == 0 {
                return Err(io::Error::other("读取更新文件失败"));
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }
        Ok(body)
    }
}

fn request_manifest(mirror: bool) -> io::Result<OnlineManifest> {
    let (host, path) = if mirror {
        ("gh-proxy.com", MIRROR_PATH)
    } else {
        ("raw.githubusercontent.com", API_PATH)
    };
    let agent = wide(USER_AGENT);
    let host = wide(host);
    let verb = wide("GET");
    let path = wide(path);
    let version = wide("HTTP/1.1");
    let headers = wide("Accept: application/json\r\n");

    unsafe {
        let session = Handle::from_raw(
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            ),
            "初始化网络请求失败",
        )?;
        WinHttpSetTimeouts(session.0, 5000, 7000, 7000, 7000);

        let connection = Handle::from_raw(
            WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0),
            "连接更新源失败",
        )?;
        let request = Handle::from_raw(
            WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                version.as_ptr(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ),
            "创建更新请求失败",
        )?;
        let sent = WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            (headers.len() - 1) as u32,
            null(),
            0,
            0,
            0,
        );
        if sent == 0 || WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(io::Error::other(format!(
                "读取更新信息失败：{}",
                io::Error::last_os_error()
            )));
        }

        let mut status = 0u32;
        let mut status_bytes = size_of::<u32>() as u32;
        let mut header_index = 0;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut status_bytes,
            &mut header_index,
        ) == 0
        {
            return Err(io::Error::other("无法读取更新源响应状态"));
        }
        if status != 200 {
            return Err(io::Error::other(format!("更新源返回 HTTP {status}")));
        }

        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available) == 0 {
                return Err(io::Error::other(format!(
                    "读取更新内容失败：{}",
                    io::Error::last_os_error()
                )));
            }
            if available == 0 {
                break;
            }
            if body.len() + available as usize > MAX_RESPONSE_BYTES {
                return Err(io::Error::other("更新日志内容超过允许大小"));
            }
            let mut chunk = vec![0; available as usize];
            let mut read = 0u32;
            if WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), available, &mut read) == 0 {
                return Err(io::Error::other(format!(
                    "读取更新内容失败：{}",
                    io::Error::last_os_error()
                )));
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }
        serde_json::from_slice(&body)
            .map_err(|error| io::Error::other(format!("更新 JSON 格式错误：{error}")))
    }
}

pub fn is_newer(remote: &str, current: &str) -> bool {
    let parse = |value: &str| {
        value
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
    };
    match (parse(remote), parse(current)) {
        (Ok(remote), Ok(current)) => {
            let max = remote.len().max(current.len());
            (0..max)
                .map(|index| {
                    remote
                        .get(index)
                        .copied()
                        .unwrap_or(0)
                        .cmp(&current.get(index).copied().unwrap_or(0))
                })
                .find(|ordering| !ordering.is_eq())
                .is_some_and(|ordering| ordering.is_gt())
        }
        _ => false,
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_comparison_ignores_invalid_and_equivalent_versions() {
        assert!(is_newer("1.6.10", "1.6.9"));
        assert!(!is_newer("1.6", "1.6.0"));
        assert!(!is_newer("1.6.7", "1.6.8"));
        assert!(!is_newer("bad", "1.6.7"));
    }

    #[test]
    fn restart_only_accepts_a_newer_toolbox_release_from_configured_sources() {
        let url = "https://github.com/Jiaozi06/preternatural_tool/releases/download/v99.1.0/LvwanToolbox-v99.1.0.exe";
        assert_eq!(release_source(url, "99.1.0").unwrap().0, "github.com");
        assert_eq!(
            release_source(&format!("https://gh-proxy.com/{url}"), "99.1.0")
                .unwrap()
                .0,
            "gh-proxy.com"
        );
        assert!(release_source(&url.replace("Jiaozi06", "other"), "99.1.0").is_err());
        assert!(release_source(url, "99.1.1").is_err());
        assert!(release_source(&url.replace("99.1.0", "0.1.0"), "0.1.0").is_err());
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(b"abc", digest).is_ok());
        assert!(verify_sha256(b"abd", digest).is_err());
    }

    #[test]
    fn restart_keeps_installed_bytes_locked_until_launch() {
        let path = std::env::temp_dir().join(format!("lvwan-test-lock-{}.tmp", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"installed")
            .unwrap();
        assert!(lock_installed(path.clone(), b"tampered!").is_err());
        let installed = lock_installed(path.clone(), b"installed").unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        drop(installed);
        fs::remove_file(path).unwrap();
    }
}
