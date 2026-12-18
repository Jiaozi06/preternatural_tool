use crate::processes::{self, RunningApp};
use crate::{card, icons, section_label, MUTED};
use eframe::egui;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::CopyFileW;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const GAME: &str = "preternatural";
const DATA: &str = "preternatural_Data";
const EXE: &str = "preternatural.exe";
const REPARSE_POINT: u32 = 0x400;
const DIRECTORY: u32 = 0x10;

struct Instance {
    name: String,
    exe: PathBuf,
    ready: bool,
    alias: bool,
}

pub struct Manager {
    active_dir: PathBuf,
    instances: Vec<Instance>,
    windows: Vec<RunningApp>,
    launched: HashMap<PathBuf, Child>,
    message: Option<String>,
    scan_error: Option<String>,
    next_refresh: Option<Instant>,
    pending_delete: Option<PathBuf>,
}

impl Default for Manager {
    fn default() -> Self {
        Self {
            active_dir: PathBuf::new(),
            instances: Vec::new(),
            windows: Vec::new(),
            launched: HashMap::new(),
            message: None,
            scan_error: None,
            next_refresh: None,
            pending_delete: None,
        }
    }
}

impl Manager {
    pub fn show(&mut self, ui: &mut egui::Ui, directory: Option<&Path>) {
        let Some(directory) = directory else {
            self.active_dir.clear();
            self.instances.clear();
            self.pending_delete = None;
            return;
        };
        if self.active_dir != directory {
            self.active_dir = directory.to_path_buf();
            self.message = None;
            self.refresh();
        }
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(section_label(icons::BROWSERS, "游戏实例"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(self.scan_error.is_none(), egui::Button::new("新增实例"))
                        .clicked()
                    {
                        self.message = Some(match create_instance(directory) {
                            Ok(number) => format!("已创建实例 {number}，共用原始 Data。"),
                            Err(error) => format!("创建失败：{error}"),
                        });
                        self.refresh();
                    }
                    if ui.button("扫描目录").clicked() {
                        self.refresh();
                    }
                });
            });
            if let Some(message) = &self.message {
                ui.label(message);
            }
            if let Some(error) = &self.scan_error {
                ui.colored_label(MUTED, error);
            }
        });

        if self.next_refresh.is_some_and(|due| Instant::now() >= due) {
            self.windows = processes::running_apps();
            self.launched
                .retain(|_, child| !matches!(child.try_wait(), Ok(Some(_))));
            self.next_refresh = Some(Instant::now() + Duration::from_secs(1));
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let mut delete = None;
        for instance in &self.instances {
            let window = self
                .windows
                .iter()
                .find(|window| processes::same_path(&window.path, &instance.exe.to_string_lossy()));
            let launching = self.launched.contains_key(&instance.exe);
            ui.add_space(8.0);
            card(ui, |ui| {
                ui.label(section_label(icons::GAME_CONTROLLER, &instance.name));
                ui.horizontal_wrapped(|ui| {
                    if let Some(window) = window {
                        ui.colored_label(crate::ACCENT, "运行中");
                        if ui.button("切换窗口").clicked() && !window.activate() {
                            self.message = Some("Windows 未切换到该窗口，可从任务栏打开。".into());
                        }
                        if ui.button("关闭窗口").clicked() {
                            self.message = Some(if window.close() {
                                "已向游戏发送关闭请求。".into()
                            } else {
                                "无法关闭该窗口，请刷新后重试。".into()
                            });
                        }
                    } else {
                        ui.label(if launching {
                            "等待游戏窗口"
                        } else if instance.ready {
                            "未启动"
                        } else if !instance.exe.is_file() {
                            "仅剩 Data 联接"
                        } else {
                            "Data 未联接到原目录"
                        });
                        if ui
                            .add_enabled(instance.ready && !launching, egui::Button::new("启动"))
                            .clicked()
                        {
                            match Command::new(&instance.exe)
                                .current_dir(&self.active_dir)
                                .spawn()
                            {
                                Ok(child) => {
                                    self.launched.insert(instance.exe.clone(), child);
                                }
                                Err(error) => self.message = Some(format!("启动失败：{error}")),
                            }
                        }
                    }
                    if instance.alias
                        && ui
                            .add_enabled(
                                window.is_none() && !launching,
                                egui::Button::new("删除实例"),
                            )
                            .clicked()
                    {
                        self.pending_delete = Some(instance.exe.clone());
                    }
                });
                if self.pending_delete.as_ref() == Some(&instance.exe) {
                    ui.label(format!("删除 {} 的 EXE 和共享 Data 联接？", instance.name));
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            self.pending_delete = None;
                        }
                        if ui
                            .add_enabled(
                                window.is_none() && !launching,
                                egui::Button::new("确认删除"),
                            )
                            .clicked()
                        {
                            delete = self.pending_delete.take();
                        }
                    });
                }
            });
        }
        if let Some(exe) = delete {
            let running = self
                .launched
                .get_mut(&exe)
                .is_some_and(|child| !matches!(child.try_wait(), Ok(Some(_))))
                || processes::running_apps()
                    .iter()
                    .any(|app| processes::same_path(&app.path, &exe.to_string_lossy()));
            self.message = Some(if running {
                "请先关闭实例，再删除。".into()
            } else {
                match delete_instance(&self.active_dir, &exe) {
                    Ok(()) => "实例已删除。".into(),
                    Err(error) => format!("删除失败：{error}"),
                }
            });
            self.refresh();
        }
    }

    fn refresh(&mut self) {
        self.pending_delete = None;
        match scan(&self.active_dir) {
            Ok(instances) => {
                self.instances = instances;
                self.scan_error = None;
            }
            Err(error) => {
                self.instances.clear();
                self.scan_error = Some(error.to_string());
            }
        }
        self.next_refresh = Some(Instant::now());
    }
}

pub fn validate_directory(root: &Path) -> io::Result<()> {
    if !root.is_absolute() || !root.join(EXE).is_file() || !root.join(DATA).is_dir() {
        return Err(io::Error::other(
            "请选择包含 preternatural.exe 和 preternatural_Data 的游戏目录。",
        ));
    }
    Ok(())
}

fn scan(root: &Path) -> io::Result<Vec<Instance>> {
    validate_directory(root)?;
    let original_data = root.join(DATA).canonicalize()?;
    let mut aliases = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if let Some((number, prefix)) = alias_prefix(&name, "_preternatural.exe") {
            if entry.file_type()?.is_file() {
                aliases.insert((number, prefix.to_owned()));
            }
        } else if let Some((number, prefix)) = alias_prefix(&name, "_preternatural_Data") {
            if shared_data_link(&entry.path(), &original_data).unwrap_or(false) {
                aliases.insert((number, prefix.to_owned()));
            }
        }
    }
    let mut instances = vec![Instance {
        name: "原版".into(),
        exe: root.join(EXE),
        ready: true,
        alias: false,
    }];
    instances.extend(aliases.into_iter().map(|(_, prefix)| {
        let exe = root.join(format!("{prefix}_{EXE}"));
        let data = root.join(format!("{prefix}_{DATA}"));
        Instance {
            name: format!("实例 {prefix}"),
            ready: exe.is_file() && shared_data_link(&data, &original_data).unwrap_or(false),
            exe,
            alias: true,
        }
    }));
    Ok(instances)
}

fn alias_prefix<'a>(name: &'a str, suffix: &str) -> Option<(u32, &'a str)> {
    let prefix = name.strip_suffix(suffix)?;
    if !prefix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((prefix.parse().ok()?, prefix))
}

fn shared_data_link(path: &Path, original_data: &Path) -> io::Result<bool> {
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    let required = REPARSE_POINT | DIRECTORY;
    Ok(attributes & required == required && path.canonicalize()? == original_data)
}

fn delete_instance(root: &Path, exe: &Path) -> io::Result<()> {
    validate_directory(root)?;
    let (_, prefix) = exe
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| alias_prefix(name, "_preternatural.exe"))
        .filter(|_| exe.parent() == Some(root))
        .ok_or_else(|| io::Error::other("只能删除当前游戏目录中的编号实例。"))?;
    let original_data = root.join(DATA).canonicalize()?;
    let data = root.join(format!("{prefix}_{DATA}"));
    let remove_link = match shared_data_link(&data, &original_data) {
        Ok(true) => true,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && data
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            false
        }
        Ok(false) => return Err(io::Error::other("实例 Data 不是指向原始 Data 的目录联接。")),
        Err(error) => return Err(error),
    };
    match exe.symlink_metadata() {
        Ok(metadata) if metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0 => {
            fs::remove_file(exe)?;
        }
        Ok(_) => return Err(io::Error::other("实例 EXE 不是普通文件。")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if remove_link {
        // Windows removes the directory entry for a junction, without traversing it.
        fs::remove_dir(data)?;
    }
    Ok(())
}

fn create_instance(root: &Path) -> io::Result<u32> {
    validate_directory(root)?;
    for number in 1..=999 {
        let exe = format!("{number}_{GAME}.exe");
        let data = format!("{number}_{DATA}");
        if [root.join(&exe), root.join(&data)].iter().any(|path| {
            !matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
        }) {
            continue;
        }
        let alias_exe = root.join(exe);
        let wide =
            |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
        // Fail if another instance claimed this filename after the check above.
        if unsafe { CopyFileW(wide(&root.join(EXE)).as_ptr(), wide(&alias_exe).as_ptr(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if let Err(error) = create_data_junction(&root.join(data), &root.join(DATA)) {
            if let Err(cleanup) = fs::remove_file(&alias_exe) {
                return Err(io::Error::other(format!(
                    "{error}。清理实例 EXE 失败：{cleanup}"
                )));
            }
            return Err(error);
        }
        return Ok(number);
    }
    Err(io::Error::other("1 到 999 的实例编号均已占用。"))
}

fn create_data_junction(link: &Path, target: &Path) -> io::Result<()> {
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("无法定位 Windows 命令提示符。"))?;
    let output = Command::new(PathBuf::from(system_root).join(r"System32\cmd.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/D", "/U", "/V:OFF", "/C"])
        .raw_arg(r#"mklink /J "%LVWAN_ALIAS_DATA%" "%LVWAN_SOURCE_DATA%""#)
        .env("LVWAN_ALIAS_DATA", link)
        .env("LVWAN_SOURCE_DATA", target)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let details: Vec<_> = output
        .stderr
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    let details = String::from_utf16_lossy(&details);
    let details = if details.trim().is_empty() {
        output.status.to_string()
    } else {
        details.trim().to_owned()
    };
    Err(io::Error::other(format!(
        "创建目录联接失败：{details}。共享游戏数据需要支持目录联接的分区，例如 NTFS。"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn creates_and_removes_a_shared_instance_with_special_characters_in_the_path() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("lvwan {nonce} 中文 & %PATH% !"));
        let original_data = root.join(DATA);
        let marker = original_data.join("asset.txt");
        let alias_exe = root.join(format!("1_{EXE}"));
        let alias_data = root.join(format!("1_{DATA}"));
        fs::create_dir_all(&original_data).unwrap();
        fs::write(root.join(EXE), b"test executable").unwrap();
        fs::write(&marker, b"shared asset").unwrap();

        let created = create_instance(&root);
        let shared = fs::read(alias_data.join("asset.txt"));
        let removed = delete_instance(&root, &alias_exe);
        let original = fs::read(&marker);
        let alias_removed = !alias_exe.exists() && !alias_data.exists();

        fs::remove_file(marker).unwrap();
        fs::remove_file(root.join(EXE)).unwrap();
        fs::remove_dir(original_data).unwrap();
        fs::remove_dir(root).unwrap();
        assert_eq!(created.unwrap(), 1);
        assert_eq!(shared.unwrap(), b"shared asset");
        removed.unwrap();
        assert_eq!(original.unwrap(), b"shared asset");
        assert!(alias_removed);
    }
}
