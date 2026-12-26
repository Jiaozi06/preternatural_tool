#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod crosshair;
mod dashboard;
mod diagnostics;
mod discard;
mod flight;
mod game_install;
mod guns;
mod instance;
mod macros;
mod multi_instance;
mod overlay;
mod processes;
mod shortcuts;
mod startup;
mod tray;
mod updates;
mod whip;
mod windows;

use eframe::egui::{self, Color32, RichText, Stroke};
use egui_phosphor::regular as icons;
use flight::{DEFAULT_JET_DELAY_MS, DEFAULT_SIDE_MS};
use macros::{
    keyboard_key, Settings, DEFAULT_DELAYS, DEFAULT_PICKUP_INTERVAL_MS, DEFAULT_SWITCH_COOLDOWN_MS,
    DISCARD_ENABLED, F_REPEAT_ENABLED, GUN_ENABLED, PICKUP_ENABLED, QUICK_ENABLED, SIDE_ENABLED,
    SPEAR_ENABLED, SPIN_ENABLED, WHIP_ENABLED, WHIP_NO_SLOW_ENABLED, WHIP_SWITCH_ENABLED,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use whip::{DEFAULT_CHARGE_MS, DEFAULT_DUAL_EQUIP_MS, DEFAULT_RECOVERY_MS, DEFAULT_WAIT_MS};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND,
};

const ACCENT: Color32 = Color32::from_rgb(101, 225, 196);
const ACCENT_TEXT: Color32 = Color32::from_rgb(12, 30, 26);
const BACKGROUND: Color32 = Color32::from_rgb(20, 25, 33);
const EDITOR_BACKGROUND: Color32 = Color32::from_rgb(24, 30, 39);
const SIDEBAR: Color32 = Color32::from_rgb(16, 21, 29);
const SURFACE: Color32 = Color32::from_rgb(31, 38, 49);
const INPUT_BACKGROUND: Color32 = Color32::from_rgb(19, 25, 34);
const CONTROL: Color32 = Color32::from_rgb(40, 50, 64);
const CONTROL_HOVER: Color32 = Color32::from_rgb(48, 61, 76);
const CONTROL_ACTIVE: Color32 = Color32::from_rgb(30, 61, 61);
const BORDER: Color32 = Color32::from_rgb(54, 65, 82);
const DIVIDER: Color32 = Color32::from_rgb(44, 54, 68);
const BLUE: Color32 = Color32::from_rgb(128, 188, 255);
const CORAL: Color32 = Color32::from_rgb(255, 158, 129);
const LILAC: Color32 = Color32::from_rgb(183, 163, 255);
const TEXT: Color32 = Color32::from_rgb(238, 242, 250);
const INPUT_TEST: bool = cfg!(feature = "input-test");
const WINDOW_TITLE: &str = if INPUT_TEST {
    concat!(
        "绿玩变异工具箱 v",
        env!("CARGO_PKG_VERSION"),
        " 一键丢弃测试版 ©Jiaozi"
    )
} else {
    concat!("绿玩变异工具箱 v", env!("CARGO_PKG_VERSION"), " ©Jiaozi")
};
const DEFAULT_WINDOW_SIZE: [f32; 2] = [1060.0, 790.0];
const MIN_WINDOW_SIZE: [f32; 2] = [800.0, 580.0];
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const MUTED: Color32 = Color32::from_rgb(165, 176, 195);
const FIELD_WIDTH: f32 = 156.0;
const FIELD_HEIGHT: f32 = 36.0;
const WINDOW_FIELD_WIDTH: f32 = 246.0;
const SLOTS: [u8; 7] = [7, 1, 2, 3, 4, 5, 6];
const SETTINGS_KEY: &str = "macro-settings";
const CONFIG_FORMAT_VERSION: u32 = 1;
const DEFAULT_QUICK: Binding = Binding::new(0x75, "F6");
const DEFAULT_CARRY: Binding = Binding::new(b'H' as u32, "H");
const DEFAULT_SIDE: Binding = Binding::new(0x76, "F7");
const DEFAULT_WHIP: Binding = Binding::new(0x78, "F9");
const DEFAULT_WHIP_SWITCH: Binding = Binding::new(0x79, "F10");
const DEFAULT_SPIN: Binding = Binding::new(0x7a, "F11");
const DEFAULT_WHIP_NO_SLOW: Binding = Binding::new(0x7b, "F12");
const DELAY_FIELDS: [&str; 5] = [
    "攻击键按住",
    "松开攻击后，等待切换",
    "切换位按住",
    "松开切换位后，等待切回",
    "武器位按住",
];

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
}

enum WorkerEvent {
    Ready,
    Failed(String),
}

struct Worker {
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    enabled: Arc<AtomicUsize>,
    cooldown: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
    events: Receiver<WorkerEvent>,
}

impl Worker {
    fn start(
        settings: Settings,
        mask: usize,
        power_epoch: Arc<AtomicUsize>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let connected = Arc::new(AtomicBool::new(false));
        let worker_connected = Arc::clone(&connected);
        let enabled = Arc::new(AtomicUsize::new(mask));
        let worker_enabled = Arc::clone(&enabled);
        let cooldown = Arc::new(AtomicUsize::new(0));
        let worker_cooldown = Arc::clone(&cooldown);
        let (sender, events) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("macro-worker".into())
            .spawn(move || {
                let _recorder = diagnostics::Recorder::start();
                let mut focus = processes::ForegroundTarget::new(settings.target_path.clone());
                let _ = sender.send(WorkerEvent::Ready);
                while !worker_stop.load(Ordering::Relaxed) {
                    let epoch = power_epoch.load(Ordering::Relaxed);
                    // Stay armed without global hooks until the selected application
                    // comes to the foreground. This also runs while hidden in the tray.
                    if epoch & 1 != 0 || focus.matching_pid() == 0 {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    let should_stop = || {
                        worker_stop.load(Ordering::Relaxed)
                            || power_epoch.load(Ordering::Relaxed) != epoch
                    };
                    let result = macros::run(
                        &settings,
                        &mut focus,
                        should_stop,
                        &worker_enabled,
                        &worker_cooldown,
                        || worker_connected.store(true, Ordering::Relaxed),
                    );
                    worker_connected.store(false, Ordering::Relaxed);
                    worker_cooldown.store(0, Ordering::Relaxed);
                    if power_epoch.load(Ordering::Relaxed) != epoch {
                        continue;
                    }
                    match result {
                        Ok(macros::RunExit::RefreshHooks) => continue,
                        Ok(macros::RunExit::Stopped) => {}
                        Err(_) if !focus.alive() => {
                            focus = processes::ForegroundTarget::new(settings.target_path.clone());
                            thread::sleep(Duration::from_millis(25));
                            continue;
                        }
                        Err(error) => {
                            let _ = sender.send(WorkerEvent::Failed(error.to_string()));
                        }
                    }
                    break;
                }
            })?;
        Ok(Self {
            stop,
            connected,
            enabled,
            cooldown,
            thread: Some(thread),
            events,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct App {
    brand_icon: Option<egui::TextureHandle>,
    landscape: Option<egui::TextureHandle>,
    multi_instance: multi_instance::Manager,
    pickup: Binding,
    pickup_enabled: bool,
    f_repeat_enabled: bool,
    pickup_interval_ms: u32,
    discard: discard::Config,
    spear: Binding,
    spear_enabled: bool,
    weapon: u8,
    swap: u8,
    attack: Binding,
    listening: Option<HotkeyField>,
    hotkey_conflict: Option<HotkeyConflict>,
    delays: [u32; 5],
    spear_cooldown_ms: u32,
    whip: Binding,
    whip_enabled: bool,
    whip_slots: [u8; 2],
    whip_equip_ms: u32,
    whip_charge_ms: u32,
    whip_wait_ms: u32,
    whip_switch: Binding,
    whip_switch_enabled: bool,
    whip_switch_slots: [u8; 2],
    whip_switch_charge_ms: u32,
    whip_switch_recovery_ms: u32,
    whip_switch_return_ms: u32,
    whip_switch_cooldown_ms: u32,
    quick: Binding,
    quick_enabled: bool,
    jet_slot: u8,
    jet_equip_delay_ms: u32,
    jet_delay_ms: u32,
    quick_carry_enabled: bool,
    quick_carry_key: Binding,
    side: Binding,
    side_enabled: bool,
    side_ms: u32,
    side_segments: Vec<flight::SideSegment>,
    side_random_max_ms: u32,
    side_toggle_mode: bool,
    quick_auto_side: bool,
    spin: Binding,
    spin_enabled: bool,
    spin_pixels: u32,
    whip_no_slow: Binding,
    gun_key: Binding,
    gun_enabled: bool,
    gun_slots: Vec<u8>,
    gun_delay_ms: u32,
    gun_cooldown_ms: u32,
    gun_auto_attack: bool,
    whip_no_slow_enabled: bool,
    revolver_slot: u8,
    whip_no_slow_charge_ms: u32,
    revolver_wait_ms: u32,
    page: Page,
    target_path: String,
    target_title: String,
    custom_game_directory: Option<PathBuf>,
    remembered_game_directory: Arc<Mutex<Option<PathBuf>>>,
    game_directory_observer: Option<mpsc::Sender<()>>,
    detected_game_install: Option<game_install::DetectedInstall>,
    game_directory_error: Option<String>,
    running_apps: Vec<processes::RunningApp>,
    apps_refreshed: Option<Instant>,
    worker: Option<Worker>,
    auto_start_hotkeys: bool,
    startup_status: Option<Result<startup::Status, String>>,
    tray: Option<tray::Tray>,
    power_epoch: Arc<AtomicUsize>,
    overlay: Option<overlay::Overlay>,
    overlay_layout: std::rc::Rc<std::cell::Cell<overlay::Layout>>,
    editing_overlay_items: bool,
    overlay_enabled: bool,
    overlay_switches: bool,
    overlay_opacity: u8,
    crosshair: crosshair::Crosshair,
    update_mirror: bool,
    update_receiver: Option<Receiver<Result<updates::OnlineManifest, String>>>,
    checking_startup_update: bool,
    startup_update_notice: Option<updates::OnlineManifest>,
    download_receiver: Option<Receiver<Result<updates::InstalledUpdate, String>>>,
    update_installed: bool,
    old_versions: Option<Vec<std::path::PathBuf>>,
    startup_cleanup_prompt: bool,
    ignore_startup_cleanup: bool,
    cleanup_status: Option<String>,
    download_status: Option<String>,
    online_manifest: Option<updates::OnlineManifest>,
    update_status: Option<String>,
    config_import: Option<String>,
    config_status: Option<String>,
    running: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    MultiInstance,
    Pickup,
    Battle,
    Flight,
    Settings,
}

impl Page {
    fn color(self) -> Color32 {
        match self {
            Self::Pickup => BLUE,
            Self::Battle => CORAL,
            Self::Flight => LILAC,
            _ => ACCENT,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Home => "首页",
            Self::Pickup => "拾取",
            Self::Battle => "战斗",
            Self::Flight => "飞行",
            Self::MultiInstance => "多开",
            Self::Settings => "设置",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Home => icons::HOUSE,
            Self::Pickup => icons::HAND_GRABBING,
            Self::Battle => icons::SWORD,
            Self::Flight => icons::AIRPLANE,
            Self::MultiInstance => icons::BROWSERS,
            Self::Settings => icons::GEAR,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyField {
    Pickup,
    Discard,
    Spear,
    Quick,
    Carry,
    Side,
    Whip,
    WhipSwitch,
    Spin,
    WhipNoSlow,
    Gun,
    Attack,
}

impl HotkeyField {
    fn name(self) -> &'static str {
        match self {
            Self::Pickup => "快捷拾取",
            Self::Discard => "一键丢弃",
            Self::Spear => "长枪瞬切",
            Self::Quick => "快速飞",
            Self::Carry => "抱人键",
            Self::Side => "左右飞",
            Self::Whip => "双鞭",
            Self::WhipSwitch => "鞭子瞬切",
            Self::Spin => "转圈圈",
            Self::WhipNoSlow => "卡鞭子无减速",
            Self::Gun => "循环切枪",
            Self::Attack => "攻击键",
        }
    }
}

#[derive(Clone, Copy)]
struct HotkeyConflict {
    destination: HotkeyField,
    occupied_by: HotkeyField,
    binding: Binding,
}

#[derive(Clone, Copy)]
struct Binding {
    code: u32,
    label: &'static str,
}

impl Binding {
    const UNBOUND: Self = Self::new(0, "—");

    const fn new(code: u32, label: &'static str) -> Self {
        Self { code, label }
    }

    fn mouse(button: egui::PointerButton) -> Self {
        match button {
            egui::PointerButton::Primary => Self::new(1, "鼠标左键"),
            egui::PointerButton::Secondary => Self::new(2, "鼠标右键"),
            egui::PointerButton::Middle => Self::new(4, "鼠标中键"),
            egui::PointerButton::Extra1 => Self::new(5, "鼠标侧键 1"),
            egui::PointerButton::Extra2 => Self::new(6, "鼠标侧键 2"),
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        use egui::PointerButton::{Extra1, Extra2, Middle, Primary, Secondary};
        let button = match code {
            1 => Primary,
            2 => Secondary,
            4 => Middle,
            5 => Extra1,
            6 => Extra2,
            _ => {
                let label = egui::Key::ALL
                    .iter()
                    .map(|key| key.name())
                    .find(|label| keyboard_key(label) == Some(code))?;
                return Some(Self::new(code, label));
            }
        };
        Some(Self::mouse(button))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ConfigBackup {
    format_version: u32,
    settings: SavedSettings,
    multi_instance_directory: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSettings {
    #[serde(default)]
    auto_start_hotkeys: bool,
    #[serde(default)]
    ignore_startup_cleanup: bool,
    pickup: u32,
    #[serde(default = "enabled_by_default")]
    pickup_enabled: bool,
    #[serde(default = "enabled_by_default")]
    f_repeat_enabled: bool,
    pickup_interval_ms: u32,
    #[serde(default)]
    discard: Option<discard::Config>,
    spear: u32,
    #[serde(default = "enabled_by_default")]
    spear_enabled: bool,
    weapon: u8,
    swap: u8,
    attack: u32,
    delays: [u32; 5],
    #[serde(default = "default_switch_cooldown_ms")]
    spear_cooldown_ms: u32,
    #[serde(default)]
    flight: SavedFlight,
    #[serde(default)]
    whip: SavedWhip,
    #[serde(default = "default_whip_equip_ms")]
    whip_equip_ms: u32,
    #[serde(default = "default_whip_switch")]
    whip_switch: SavedWhip,
    #[serde(default = "default_whip_switch_return_ms")]
    whip_switch_return_ms: u32,
    #[serde(default = "default_switch_cooldown_ms")]
    whip_switch_cooldown_ms: u32,
    #[serde(default)]
    target_path: String,
    #[serde(default)]
    target_title: String,
    #[serde(default)]
    custom_game_directory: Option<PathBuf>,
    #[serde(default)]
    remembered_game_directory: Option<PathBuf>,
    #[serde(default = "enabled_by_default")]
    overlay_enabled: bool,
    #[serde(default = "enabled_by_default")]
    overlay_switches: bool,
    #[serde(default = "default_overlay_opacity")]
    overlay_opacity: u8,
    #[serde(default)]
    overlay_layout: overlay::Layout,
    #[serde(default)]
    crosshair: crosshair::Settings,
    #[serde(default)]
    spin: SavedSpin,
    #[serde(default)]
    whip_no_slow: SavedWhipNoSlow,
    #[serde(default)]
    gun_cycle: Option<SavedGuns>,
    #[serde(default)]
    update_mirror: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedGuns {
    key: u32,
    enabled: bool,
    slots: Vec<u8>,
    delay_ms: u32,
    #[serde(default = "default_gun_cooldown_ms")]
    cooldown_ms: u32,
    #[serde(default)]
    auto_attack: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedWhipNoSlow {
    key: u32,
    enabled: bool,
    slot: u8,
    charge_ms: u32,
    #[serde(default = "default_revolver_wait_ms")]
    revolver_wait_ms: u32,
}

fn default_revolver_wait_ms() -> u32 {
    1000
}

impl Default for SavedWhipNoSlow {
    fn default() -> Self {
        Self {
            key: DEFAULT_WHIP_NO_SLOW.code,
            enabled: false,
            slot: 2,
            charge_ms: 1000,
            revolver_wait_ms: default_revolver_wait_ms(),
        }
    }
}

fn default_switch_cooldown_ms() -> u32 {
    DEFAULT_SWITCH_COOLDOWN_MS
}

fn default_gun_cooldown_ms() -> u32 {
    350
}

fn default_whip_equip_ms() -> u32 {
    DEFAULT_DUAL_EQUIP_MS
}

fn default_overlay_opacity() -> u8 {
    90
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSpin {
    key: u32,
    enabled: bool,
    pixels: u32,
}

impl Default for SavedSpin {
    fn default() -> Self {
        Self {
            key: DEFAULT_SPIN.code,
            enabled: true,
            pixels: 8,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedFlight {
    quick: u32,
    quick_enabled: bool,
    jet_slot: u8,
    #[serde(default = "flight::default_equip_delay_ms")]
    jet_equip_delay_ms: u32,
    jet_delay_ms: u32,
    #[serde(default)]
    quick_carry_enabled: bool,
    #[serde(default = "default_carry_code")]
    quick_carry_key: u32,
    side: u32,
    side_enabled: bool,
    #[serde(deserialize_with = "deserialize_side_interval")]
    side_ms: u32,
    #[serde(default = "flight::default_side_segments")]
    side_segments: Vec<flight::SideSegment>,
    #[serde(default)]
    side_random_max_ms: u32,
    #[serde(default)]
    side_toggle_mode: bool,
    #[serde(default)]
    quick_auto_side: bool,
}

fn default_carry_code() -> u32 {
    DEFAULT_CARRY.code
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SavedSideInterval {
    Single(u32),
    Legacy([u32; 2]),
}

fn deserialize_side_interval<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        match <SavedSideInterval as serde::Deserialize>::deserialize(deserializer)? {
            SavedSideInterval::Single(value) => value,
            SavedSideInterval::Legacy([a, b]) => ((u64::from(a) + u64::from(b)) / 2) as u32,
        },
    )
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedWhip {
    key: u32,
    enabled: bool,
    slots: [u8; 2],
    charge_ms: u32,
    wait_ms: u32,
}

impl Default for SavedWhip {
    fn default() -> Self {
        Self {
            key: DEFAULT_WHIP.code,
            enabled: true,
            slots: [1, 2],
            charge_ms: DEFAULT_CHARGE_MS,
            wait_ms: DEFAULT_WAIT_MS,
        }
    }
}

fn default_whip_switch() -> SavedWhip {
    SavedWhip {
        key: DEFAULT_WHIP_SWITCH.code,
        wait_ms: DEFAULT_RECOVERY_MS,
        ..SavedWhip::default()
    }
}

impl Default for SavedFlight {
    fn default() -> Self {
        Self {
            quick: DEFAULT_QUICK.code,
            quick_enabled: true,
            jet_slot: 7,
            jet_equip_delay_ms: flight::default_equip_delay_ms(),
            jet_delay_ms: DEFAULT_JET_DELAY_MS,
            quick_carry_enabled: false,
            quick_carry_key: default_carry_code(),
            side: DEFAULT_SIDE.code,
            side_enabled: true,
            side_ms: DEFAULT_SIDE_MS,
            side_segments: flight::default_side_segments(),
            side_random_max_ms: 0,
            side_toggle_mode: false,
            quick_auto_side: false,
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

fn default_whip_switch_return_ms() -> u32 {
    20
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        setup_style(ctx);
        let no_slow = SavedWhipNoSlow::default();
        Self {
            pickup: Binding::new(u32::from(b'G'), "G"),
            multi_instance: multi_instance::Manager::default(),
            pickup_enabled: true,
            f_repeat_enabled: true,
            pickup_interval_ms: DEFAULT_PICKUP_INTERVAL_MS,
            discard: discard::Config::default(),
            spear: Binding::new(u32::from(b'H'), "H"),
            spear_enabled: true,
            weapon: 1,
            swap: 2,
            attack: Binding::mouse(egui::PointerButton::Primary),
            listening: None,
            hotkey_conflict: None,
            delays: DEFAULT_DELAYS,
            spear_cooldown_ms: DEFAULT_SWITCH_COOLDOWN_MS,
            whip: DEFAULT_WHIP,
            whip_enabled: true,
            whip_slots: [1, 2],
            whip_equip_ms: DEFAULT_DUAL_EQUIP_MS,
            whip_charge_ms: DEFAULT_CHARGE_MS,
            whip_wait_ms: DEFAULT_WAIT_MS,
            whip_switch: DEFAULT_WHIP_SWITCH,
            whip_switch_enabled: true,
            whip_switch_slots: [1, 2],
            whip_switch_charge_ms: DEFAULT_CHARGE_MS,
            whip_switch_recovery_ms: DEFAULT_RECOVERY_MS,
            whip_switch_return_ms: default_whip_switch_return_ms(),
            whip_switch_cooldown_ms: DEFAULT_SWITCH_COOLDOWN_MS,
            quick: DEFAULT_QUICK,
            quick_enabled: true,
            jet_slot: 7,
            jet_equip_delay_ms: flight::default_equip_delay_ms(),
            jet_delay_ms: DEFAULT_JET_DELAY_MS,
            quick_carry_enabled: false,
            quick_carry_key: DEFAULT_CARRY,
            side: DEFAULT_SIDE,
            side_enabled: true,
            side_ms: DEFAULT_SIDE_MS,
            side_segments: flight::default_side_segments(),
            side_random_max_ms: 0,
            side_toggle_mode: false,
            quick_auto_side: false,
            spin: DEFAULT_SPIN,
            spin_enabled: true,
            spin_pixels: 8,
            whip_no_slow: DEFAULT_WHIP_NO_SLOW,
            gun_key: Binding::UNBOUND,
            gun_enabled: false,
            gun_slots: vec![1, 2],
            gun_delay_ms: 150,
            gun_cooldown_ms: default_gun_cooldown_ms(),
            gun_auto_attack: false,
            whip_no_slow_enabled: no_slow.enabled,
            revolver_slot: no_slow.slot,
            whip_no_slow_charge_ms: no_slow.charge_ms,
            revolver_wait_ms: no_slow.revolver_wait_ms,
            page: Page::Home,
            brand_icon: None,
            landscape: None,
            target_path: String::new(),
            target_title: String::new(),
            custom_game_directory: None,
            remembered_game_directory: Arc::default(),
            game_directory_observer: None,
            detected_game_install: None,
            game_directory_error: None,
            running_apps: Vec::new(),
            apps_refreshed: None,
            worker: None,
            auto_start_hotkeys: false,
            startup_status: None,
            tray: None,
            power_epoch: Arc::new(AtomicUsize::new(0)),
            overlay: None,
            overlay_layout: Default::default(),
            editing_overlay_items: false,
            overlay_enabled: true,
            overlay_switches: true,
            overlay_opacity: default_overlay_opacity(),
            crosshair: Default::default(),
            update_mirror: false,
            update_receiver: None,
            checking_startup_update: false,
            startup_update_notice: None,
            download_receiver: None,
            update_installed: false,
            old_versions: None,
            startup_cleanup_prompt: false,
            ignore_startup_cleanup: false,
            cleanup_status: None,
            download_status: None,
            online_manifest: None,
            update_status: None,
            config_import: None,
            config_status: None,
            running: false,
            error: None,
        }
    }

    fn settings(&self) -> Result<Settings, &str> {
        let pickup = self.pickup.code;
        let spear = self.spear.code;
        let bindings = self.trigger_bindings().map(|(_, key)| key.code);
        if bindings
            .iter()
            .enumerate()
            .any(|(index, code)| *code != 0 && bindings[..index].contains(code))
        {
            return Err("请为各功能设置不同的热键。");
        }
        if self.weapon == self.swap {
            return Err("武器位和切换位需要使用不同的数字。");
        }
        if self.whip_slots[0] == self.whip_slots[1] {
            return Err("一鞭位和二鞭位需要使用不同的数字。");
        }
        if self.whip_switch_slots[0] == self.whip_switch_slots[1] {
            return Err("鞭子瞬切的武器位和物品位需要使用不同的数字。");
        }
        Ok(Settings {
            pickup,
            pickup_interval_ms: self.pickup_interval_ms,
            discard: self.discard,
            spear,
            weapon: u32::from(b'0' + self.weapon),
            swap: u32::from(b'0' + self.swap),
            attack: self.attack.code,
            delays: self.delays,
            spear_cooldown_ms: self.spear_cooldown_ms,
            quick: self.quick.code,
            jet_slot: u32::from(b'0' + self.jet_slot),
            jet_equip_delay_ms: self.jet_equip_delay_ms,
            jet_delay_ms: self.jet_delay_ms,
            quick_carry_key: self
                .quick_carry_enabled
                .then_some(self.quick_carry_key.code),
            side: self.side.code,
            side_ms: self.side_ms.max(1),
            side_segments: {
                let mut segments = self.side_segments.clone();
                segments.sort_by_key(|segment| segment.after_ms);
                for segment in &mut segments {
                    segment.duration_ms = segment.duration_ms.max(1);
                }
                segments
            },
            side_random_max_ms: self.side_random_max_ms,
            side_toggle_mode: self.side_toggle_mode,
            quick_auto_side: self.quick_auto_side,
            target_path: self.target_path.clone(),
            whip: self.whip.code,
            whip_slots: self.whip_slots.map(|slot| u32::from(b'0' + slot)),
            whip_equip_ms: self.whip_equip_ms,
            whip_charge_ms: self.whip_charge_ms,
            whip_wait_ms: self.whip_wait_ms,
            whip_switch: self.whip_switch.code,
            whip_switch_slots: self.whip_switch_slots.map(|slot| u32::from(b'0' + slot)),
            whip_switch_charge_ms: self.whip_switch_charge_ms,
            whip_switch_recovery_ms: self.whip_switch_recovery_ms,
            whip_switch_return_ms: self.whip_switch_return_ms,
            whip_switch_cooldown_ms: self.whip_switch_cooldown_ms,
            spin: self.spin.code,
            spin_pixels: self.spin_pixels,
            whip_no_slow: self.whip_no_slow.code,
            gun_key: self.gun_key.code,
            gun_slots: self.gun_slots.clone(),
            gun_delay_ms: self.gun_delay_ms,
            gun_cooldown_ms: self.gun_cooldown_ms,
            gun_auto_attack: self.gun_auto_attack,
            revolver_slot: u32::from(b'0' + self.revolver_slot),
            whip_no_slow_charge_ms: self.whip_no_slow_charge_ms,
            revolver_wait_ms: self.revolver_wait_ms,
        })
    }

    fn restore(&mut self, storage: &dyn eframe::Storage) {
        let Some(saved) = eframe::get_value::<SavedSettings>(storage, SETTINGS_KEY) else {
            return;
        };
        self.apply_settings(saved);
    }

    fn apply_feature_parameters(&mut self, saved: &SavedSettings) {
        if let Some(guns) = &saved.gun_cycle {
            self.gun_delay_ms = guns.delay_ms.min(60_000);
            self.gun_cooldown_ms = guns.cooldown_ms.min(60_000);
        }
        self.pickup_interval_ms = saved.pickup_interval_ms.max(1);
        if let Some(config) = saved.discard {
            self.discard.hold_ms = config.hold_ms.clamp(1, 60_000);
            self.discard.interval_ms = config.interval_ms.clamp(2, 1000);
        }
        self.delays = saved.delays;
        self.delays[2] = self.delays[2].max(20);
        self.delays[4] = self.delays[4].max(20);
        self.spear_cooldown_ms = saved.spear_cooldown_ms;
        self.whip_charge_ms = saved.whip.charge_ms.max(1);
        self.whip_equip_ms = saved.whip_equip_ms;
        self.whip_wait_ms = saved.whip.wait_ms;
        self.whip_switch_charge_ms = saved.whip_switch.charge_ms.max(1);
        self.whip_switch_recovery_ms = saved.whip_switch.wait_ms;
        self.whip_switch_return_ms = saved.whip_switch_return_ms;
        self.whip_switch_cooldown_ms = saved.whip_switch_cooldown_ms;
        self.spin_pixels = saved.spin.pixels.max(1);
        self.whip_no_slow_charge_ms = saved.whip_no_slow.charge_ms.clamp(10, 60_000);
        self.revolver_wait_ms = saved.whip_no_slow.revolver_wait_ms.clamp(10, 60_000);
        self.jet_equip_delay_ms = saved.flight.jet_equip_delay_ms;
        self.jet_delay_ms = saved.flight.jet_delay_ms;
        self.side_ms = saved.flight.side_ms.max(1);
        self.side_segments.clone_from(&saved.flight.side_segments);
        self.side_random_max_ms = saved.flight.side_random_max_ms;
    }

    fn apply_settings(&mut self, saved: SavedSettings) {
        self.apply_feature_parameters(&saved);
        // Slots belong to the local loadout, not an imported timing preset.
        let valid_pair = |[a, b]: [u8; 2]| a != b && SLOTS.contains(&a) && SLOTS.contains(&b);
        if valid_pair([saved.weapon, saved.swap]) {
            self.weapon = saved.weapon;
            self.swap = saved.swap;
        }
        if valid_pair(saved.whip.slots) {
            self.whip_slots = saved.whip.slots;
        }
        if valid_pair(saved.whip_switch.slots) {
            self.whip_switch_slots = saved.whip_switch.slots;
        }
        if SLOTS.contains(&saved.whip_no_slow.slot) {
            self.revolver_slot = saved.whip_no_slow.slot;
        }
        if SLOTS.contains(&saved.flight.jet_slot) {
            self.jet_slot = saved.flight.jet_slot;
        }
        self.auto_start_hotkeys = saved.auto_start_hotkeys;
        self.ignore_startup_cleanup = saved.ignore_startup_cleanup;
        self.pickup = restore_binding(saved.pickup, Binding::new(b'G' as u32, "G"), &[], false);
        self.spear = restore_binding(
            saved.spear,
            Binding::new(b'H' as u32, "H"),
            &[self.pickup.code],
            false,
        );
        self.attack = Binding::from_code(saved.attack)
            .unwrap_or_else(|| Binding::mouse(egui::PointerButton::Primary));
        self.pickup_enabled = saved.pickup_enabled;
        self.f_repeat_enabled = saved.f_repeat_enabled;
        self.spear_enabled = saved.spear_enabled;
        let flight = saved.flight;
        let existing = [self.pickup.code, self.spear.code];
        self.quick = restore_binding(flight.quick, DEFAULT_QUICK, &existing, true);
        self.side = restore_binding(
            flight.side,
            DEFAULT_SIDE,
            &[existing[0], existing[1], self.quick.code],
            true,
        );
        let whip = saved.whip;
        self.whip = restore_binding(
            whip.key,
            DEFAULT_WHIP,
            &[existing[0], existing[1], self.quick.code, self.side.code],
            false,
        );
        self.whip_enabled = whip.enabled;
        let whip_switch = saved.whip_switch;
        self.whip_switch = restore_binding(
            whip_switch.key,
            DEFAULT_WHIP_SWITCH,
            &[
                existing[0],
                existing[1],
                self.quick.code,
                self.side.code,
                self.whip.code,
            ],
            false,
        );
        self.whip_switch_enabled = whip_switch.enabled;
        let spin = saved.spin;
        self.spin = restore_binding(
            spin.key,
            DEFAULT_SPIN,
            &[
                self.pickup.code,
                self.spear.code,
                self.quick.code,
                self.side.code,
                self.whip.code,
                self.whip_switch.code,
            ],
            false,
        );
        self.spin_enabled = spin.enabled;
        let no_slow = saved.whip_no_slow;
        self.whip_no_slow = restore_binding(
            no_slow.key,
            DEFAULT_WHIP_NO_SLOW,
            &[
                self.pickup.code,
                self.spear.code,
                self.quick.code,
                self.side.code,
                self.whip.code,
                self.whip_switch.code,
                self.spin.code,
            ],
            false,
        );
        self.whip_no_slow_enabled = no_slow.enabled;
        if let Some(guns) = saved.gun_cycle {
            self.gun_key = Binding::from_code(guns.key)
                .filter(|key| {
                    key.code != 1
                        && !self.trigger_bindings().iter().any(|(field, other)| {
                            *field != HotkeyField::Gun && other.code == key.code
                        })
                })
                .unwrap_or(Binding::UNBOUND);
            self.gun_enabled = guns.enabled && guns::valid_slots(&guns.slots);
            self.gun_auto_attack = guns.auto_attack;
            if guns::valid_slots(&guns.slots) {
                self.gun_slots = guns.slots;
            }
        }
        self.discard.enabled =
            saved.discard.is_some_and(|config| config.enabled) && self.g_owner().is_none();
        self.quick_enabled = flight.quick_enabled;
        self.side_enabled = flight.side_enabled;
        self.quick_carry_enabled = flight.quick_carry_enabled;
        self.quick_carry_key = Binding::from_code(flight.quick_carry_key)
            .filter(|binding| binding.code > 6 && binding.code != 0x20)
            .unwrap_or(DEFAULT_CARRY);
        self.side_toggle_mode = flight.side_toggle_mode;
        self.quick_auto_side = flight.quick_auto_side;
        self.target_path = saved.target_path;
        self.target_title = saved.target_title;
        self.custom_game_directory = saved.custom_game_directory;
        *self.remembered_game_directory.lock().unwrap() = saved.remembered_game_directory;
        self.overlay_enabled = saved.overlay_enabled;
        self.overlay_switches = saved.overlay_switches;
        self.overlay_opacity = saved.overlay_opacity.clamp(20, 100);
        self.overlay_layout.set(overlay::Layout {
            items: saved.overlay_layout.items & overlay::ALL_ITEMS,
            ..saved.overlay_layout
        });
        self.crosshair.restore(saved.crosshair);
        if self.update_mirror != saved.update_mirror {
            self.update_mirror = saved.update_mirror;
            self.update_receiver = None;
            self.checking_startup_update = false;
            self.online_manifest = None;
            self.update_status = None;
        }
    }

    fn enabled_mask(&self) -> usize {
        (usize::from(self.pickup_enabled && self.pickup.code != 0) * PICKUP_ENABLED)
            | (usize::from(self.f_repeat_enabled) * F_REPEAT_ENABLED)
            | (usize::from(self.discard.enabled) * DISCARD_ENABLED)
            | (usize::from(self.spear_enabled) * SPEAR_ENABLED)
            | (usize::from(self.quick_enabled) * QUICK_ENABLED)
            | (usize::from(self.side_enabled) * SIDE_ENABLED)
            | (usize::from(self.whip_enabled) * WHIP_ENABLED)
            | (usize::from(self.whip_switch_enabled) * WHIP_SWITCH_ENABLED)
            | (usize::from(self.spin_enabled) * SPIN_ENABLED)
            | (usize::from(self.whip_no_slow_enabled) * WHIP_NO_SLOW_ENABLED)
            | (usize::from(self.gun_enabled && self.gun_key.code != 0) * GUN_ENABLED)
    }

    fn bound_mask(&self) -> usize {
        // trigger_bindings has the same bit order as Hotkeys::install.
        self.trigger_bindings().iter().enumerate().fold(
            F_REPEAT_ENABLED | (usize::from(self.g_owner().is_none()) * DISCARD_ENABLED),
            |mask, (i, (_, key))| mask | (usize::from(key.code != 0) << i),
        )
    }

    fn sync_overlay(&mut self) {
        let changes = self
            .overlay
            .as_ref()
            .map_or(0, overlay::Overlay::take_changes);
        if changes != 0 {
            self.toggle_features(changes);
        }
    }

    fn toggle_features(&mut self, changes: usize) {
        for (bit, enabled) in [
            (PICKUP_ENABLED, &mut self.pickup_enabled),
            (F_REPEAT_ENABLED, &mut self.f_repeat_enabled),
            (DISCARD_ENABLED, &mut self.discard.enabled),
            (SPEAR_ENABLED, &mut self.spear_enabled),
            (QUICK_ENABLED, &mut self.quick_enabled),
            (SIDE_ENABLED, &mut self.side_enabled),
            (WHIP_ENABLED, &mut self.whip_enabled),
            (WHIP_SWITCH_ENABLED, &mut self.whip_switch_enabled),
            (SPIN_ENABLED, &mut self.spin_enabled),
            (WHIP_NO_SLOW_ENABLED, &mut self.whip_no_slow_enabled),
            (GUN_ENABLED, &mut self.gun_enabled),
        ] {
            if changes & bit != 0 {
                *enabled = !*enabled;
            }
        }
    }

    fn start(&mut self) {
        self.listening = None;
        self.error = None;
        if instance::other_window() {
            self.error = Some("另一个工具箱实例仍在运行，请先退出旧版（含托盘）。".into());
            return;
        }
        if self.target_path.is_empty() {
            if let Some((directory, _)) = self.effective_game_directory() {
                self.target_path = directory
                    .join(game_install::GAME_EXE)
                    .to_string_lossy()
                    .into_owned();
                self.target_title = "超自然行动组".into();
            } else {
                self.page = Page::Settings;
                self.error = Some("未找到游戏目录，请先选择目标窗口或设置游戏目录。".into());
                return;
            }
        }
        let result = self.settings().map_err(str::to_owned).and_then(|settings| {
            Worker::start(settings, self.enabled_mask(), Arc::clone(&self.power_epoch))
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(worker) => {
                if let Some(tray) = &self.tray {
                    tray.set_worker_stop(Some(Arc::clone(&worker.stop)));
                }
                self.worker = Some(worker);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn stop(&mut self) {
        if let Some(tray) = &self.tray {
            tray.set_worker_stop(None);
        }
        self.worker = None;
        self.running = false;
    }

    fn fetch_online_manifest(&mut self) {
        self.checking_startup_update = false;
        self.online_manifest = None;
        self.update_status = Some("正在获取在线信息…".into());
        let mirror = self.update_mirror;
        let (sender, receiver) = mpsc::channel();
        self.update_receiver = Some(receiver);
        if let Err(error) = thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let _ = sender.send(updates::fetch_manifest(mirror));
            })
        {
            self.update_receiver = None;
            self.update_status = Some(format!("检查失败：{error}"));
        }
    }

    fn check_startup_update(&mut self) {
        self.fetch_online_manifest();
        self.checking_startup_update = self.update_receiver.is_some();
    }

    fn show_startup_update(&mut self, ctx: &egui::Context) {
        let Some(manifest) = &self.startup_update_notice else {
            return;
        };
        let mut download = false;
        let mut dismiss = false;
        egui::Window::new("发现新版本")
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!(
                    "v{} 已可下载。当前版本 v{}",
                    manifest.version, CURRENT_VERSION
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    dismiss = ui.button("稍后").clicked();
                    download = ui.button("更新并重启工具箱").clicked();
                });
            });
        if download {
            if let Some(manifest) = self.startup_update_notice.take() {
                self.download_update(manifest, ctx);
                self.page = Page::Settings;
            }
        } else if dismiss || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.startup_update_notice = None;
        }
    }

    fn download_update(&mut self, manifest: updates::OnlineManifest, ctx: &egui::Context) {
        if self.download_receiver.is_some() || self.update_installed {
            return;
        }
        self.download_status = Some(format!(
            "正在下载 v{}，更新成功后将自动重启工具箱。",
            manifest.version
        ));
        let mirror = self.update_mirror;
        let ctx = ctx.clone();
        let wake = self.tray.as_ref().map(tray::Tray::update_notifier);
        let (sender, receiver) = mpsc::channel();
        self.download_receiver = Some(receiver);
        if let Err(error) = thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                if sender
                    .send(updates::download_update(&manifest, mirror))
                    .is_ok()
                {
                    if let Some(wake) = wake {
                        wake();
                    }
                    ctx.request_repaint();
                }
            })
        {
            self.download_receiver = None;
            self.download_status = Some(format!("启动下载失败：{error}"));
        }
    }

    fn scan_old_versions(&mut self, starting_up: bool) {
        self.old_versions = None;
        self.cleanup_status = None;
        match updates::old_executables() {
            Ok(paths) if paths.is_empty() => {
                if !starting_up {
                    self.cleanup_status = Some("当前目录没有可清理的旧版本。".into())
                }
            }
            Ok(paths) => {
                self.old_versions = Some(paths);
                self.startup_cleanup_prompt = starting_up;
            }
            Err(error) => self.cleanup_status = Some(format!("检查旧版本失败：{error}")),
        }
    }

    fn show_startup_cleanup(&mut self, ctx: &egui::Context) {
        let mut remove = false;
        let mut dismiss = false;
        egui::Window::new("发现旧版本")
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .default_width(340.0)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                if let Some(paths) = &self.old_versions {
                    show_old_version_list(ui, paths);
                    ui.add_space(8.0);
                    ui.checkbox(&mut self.ignore_startup_cleanup, "以后不再提示");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        dismiss = ui.button("保留旧版").clicked();
                        remove = ui.button("删除列出的旧版").clicked();
                    });
                } else {
                    if let Some(status) = &self.cleanup_status {
                        ui.label(status);
                    }
                    dismiss = ui.button("确定").clicked();
                }
            });
        if dismiss || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.old_versions = None;
            self.startup_cleanup_prompt = false;
        } else if remove {
            self.remove_listed_old_versions();
        }
    }

    fn remove_listed_old_versions(&mut self) {
        let Some(paths) = self.old_versions.take() else {
            return;
        };
        if let Err(error) =
            std::env::current_exe().and_then(|exe| shortcuts::set_desktop_shortcut_target(&exe))
        {
            self.cleanup_status = Some(format!("无法将桌面快捷方式指向当前入口：{error}"));
            return;
        }
        let removed = paths
            .iter()
            .filter(|path| updates::remove_old_executable(path).is_ok())
            .count();
        let failed = paths.len() - removed;
        self.cleanup_status = Some(if failed == 0 {
            format!("已删除 {removed} 个旧版。")
        } else {
            format!("已删除 {removed} 个旧版，{failed} 个未能删除。")
        });
    }

    fn old_version_controls(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.ignore_startup_cleanup, "忽略启动时的旧版清理提示");
        if ui.button("检查旧版本").clicked() {
            self.scan_old_versions(false);
        }
        if let Some(paths) = &self.old_versions {
            show_old_version_list(ui, paths);
            let (remove, cancel) = ui
                .horizontal(|ui| {
                    (
                        ui.button("确认删除这些旧版").clicked(),
                        ui.button("取消").clicked(),
                    )
                })
                .inner;
            if cancel {
                self.old_versions = None;
            } else if remove {
                self.remove_listed_old_versions();
            }
        }
        if let Some(status) = &self.cleanup_status {
            ui.label(status);
        }
    }

    fn capture_hotkey(&mut self, ctx: &egui::Context) -> bool {
        let Some(field) = self.listening else {
            return false;
        };
        let enabled = match field {
            HotkeyField::Pickup => self.pickup_enabled,
            HotkeyField::Discard => false,
            HotkeyField::Spear | HotkeyField::Attack => self.spear_enabled,
            HotkeyField::Quick => self.quick_enabled,
            HotkeyField::Carry => self.quick_enabled && self.quick_carry_enabled,
            HotkeyField::Side => self.side_enabled,
            HotkeyField::Whip => self.whip_enabled,
            HotkeyField::WhipSwitch => self.whip_switch_enabled,
            HotkeyField::Spin => self.spin_enabled,
            HotkeyField::WhipNoSlow => self.whip_no_slow_enabled,
            HotkeyField::Gun => self.gun_enabled,
        };
        if !enabled {
            self.listening = None;
            self.error = None;
            return false;
        }
        let event = ctx.input_mut(|input| {
            let event = input.events.iter().position(|event| match event {
                egui::Event::Key {
                    pressed: true,
                    repeat: false,
                    ..
                } => true,
                egui::Event::PointerButton {
                    button,
                    pressed: false,
                    ..
                } => {
                    field != HotkeyField::Carry
                        && (*button != egui::PointerButton::Primary || field == HotkeyField::Attack)
                }
                _ => false,
            })?;
            Some(input.events.remove(event))
        });
        let (binding, mouse_click) = match event {
            Some(egui::Event::Key {
                key: egui::Key::Escape,
                ..
            }) => {
                self.listening = None;
                self.error = None;
                return false;
            }
            Some(egui::Event::Key { key, modifiers, .. }) => {
                let label = key.name();
                let Some(code) = keyboard_key(label).filter(|_| modifiers.is_none()) else {
                    self.error = Some("请按一个受支持的键盘键或鼠标键。Esc 可取消。".into());
                    return false;
                };
                (Binding::new(code, label), false)
            }
            Some(egui::Event::PointerButton { button, .. }) => (
                Binding::mouse(button),
                button == egui::PointerButton::Primary,
            ),
            _ => return false,
        };
        if field == HotkeyField::Carry && binding.code == 0x20 {
            self.error = Some("空格用于跳跃，请为抱人选择其他键。".into());
            return false;
        }
        if matches!(
            field,
            HotkeyField::Quick | HotkeyField::Side | HotkeyField::Spin
        ) && binding.code == 0x20
        {
            self.error = Some("空格用于停止快速飞，请为飞行选择其他热键。".into());
            return false;
        }
        self.listening = None;
        self.error = None;
        if !matches!(field, HotkeyField::Attack | HotkeyField::Carry) {
            if let Some((occupied_by, _)) = self
                .trigger_bindings()
                .into_iter()
                .chain(
                    self.discard
                        .enabled
                        .then_some((HotkeyField::Discard, Binding::new(discard::VK_G, "G"))),
                )
                .find(|(other, assigned)| *other != field && binding.code == assigned.code)
            {
                self.hotkey_conflict = Some(HotkeyConflict {
                    destination: field,
                    occupied_by,
                    binding,
                });
                return true;
            }
        }
        self.set_binding(field, binding);
        mouse_click
    }

    fn trigger_bindings(&self) -> [(HotkeyField, Binding); 9] {
        [
            (HotkeyField::Pickup, self.pickup),
            (HotkeyField::Spear, self.spear),
            (HotkeyField::Quick, self.quick),
            (HotkeyField::Side, self.side),
            (HotkeyField::Whip, self.whip),
            (HotkeyField::WhipSwitch, self.whip_switch),
            (HotkeyField::Spin, self.spin),
            (HotkeyField::WhipNoSlow, self.whip_no_slow),
            (HotkeyField::Gun, self.gun_key),
        ]
    }

    fn g_owner(&self) -> Option<HotkeyField> {
        self.trigger_bindings()
            .into_iter()
            .find(|(_, key)| key.code == discard::VK_G)
            .map(|(field, _)| field)
    }

    fn set_binding(&mut self, field: HotkeyField, binding: Binding) {
        let target = match field {
            HotkeyField::Discard => {
                self.discard.enabled = binding.code == discard::VK_G;
                return;
            }
            HotkeyField::Pickup => &mut self.pickup,
            HotkeyField::Spear => &mut self.spear,
            HotkeyField::Quick => &mut self.quick,
            HotkeyField::Carry => &mut self.quick_carry_key,
            HotkeyField::Side => &mut self.side,
            HotkeyField::Whip => &mut self.whip,
            HotkeyField::WhipSwitch => &mut self.whip_switch,
            HotkeyField::Spin => &mut self.spin,
            HotkeyField::WhipNoSlow => &mut self.whip_no_slow,
            HotkeyField::Gun => &mut self.gun_key,
            HotkeyField::Attack => &mut self.attack,
        };
        *target = binding;
    }

    fn resolve_hotkey_conflict(&mut self, confirmed: bool) {
        if let Some(conflict) = self.hotkey_conflict.take() {
            if confirmed {
                self.set_binding(conflict.occupied_by, Binding::UNBOUND);
                self.set_binding(conflict.destination, conflict.binding);
            }
        }
    }

    fn show_hotkey_conflict(&mut self, ctx: &egui::Context) {
        let Some(conflict) = self.hotkey_conflict else {
            return;
        };
        let mut decision = None;
        egui::Window::new("热键已被占用")
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_max_width(360.0);
                ui.label(format!(
                    "是否将「{}」的热键设置为「{}」？",
                    conflict.destination.name(),
                    conflict.binding.label,
                ));
                if conflict.occupied_by == HotkeyField::Discard {
                    ui.label("G 已用于「一键丢弃」。继续设置会关闭一键丢弃。");
                } else {
                    ui.label(format!(
                        "该热键已被「{}」占用。继续设置会解除该功能的热键。",
                        conflict.occupied_by.name()
                    ));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        decision = Some(false);
                    }
                    if ui.button("确定").clicked() {
                        decision = Some(true);
                    }
                });
            });
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            decision = Some(false);
        }
        if let Some(confirmed) = decision {
            self.resolve_hotkey_conflict(confirmed);
        }
    }

    fn hotkey_button(&mut self, ui: &mut egui::Ui, field: HotkeyField) {
        let listening = self.listening == Some(field);
        let label = match field {
            HotkeyField::Pickup => self.pickup.label,
            HotkeyField::Discard => "G",
            HotkeyField::Spear => self.spear.label,
            HotkeyField::Quick => self.quick.label,
            HotkeyField::Carry => self.quick_carry_key.label,
            HotkeyField::Side => self.side.label,
            HotkeyField::Whip => self.whip.label,
            HotkeyField::WhipSwitch => self.whip_switch.label,
            HotkeyField::Spin => self.spin.label,
            HotkeyField::WhipNoSlow => self.whip_no_slow.label,
            HotkeyField::Gun if self.gun_key.code == 0 => "点击设置",
            HotkeyField::Gun => self.gun_key.label,
            HotkeyField::Attack => self.attack.label,
        };
        let button = if listening {
            egui::Button::new(RichText::new("请按键 · Esc 取消").color(ACCENT))
                .fill(Color32::from_rgb(38, 67, 66))
                .stroke(Stroke::new(1.0_f32, ACCENT))
        } else {
            egui::Button::new(RichText::new(label).color(ACCENT))
                .fill(CONTROL_ACTIVE)
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 99, 93)))
        };
        let response =
            ui.add_sized(field_size(), button)
                .on_hover_text(if field == HotkeyField::Carry {
                    "点击后按键盘键，Esc 取消"
                } else if field == HotkeyField::Attack {
                    "点击后按键盘键或鼠标键"
                } else {
                    "支持字母、数字、功能键、空格、Tab 和鼠标右键、中键、侧键"
                });
        if response.clicked() {
            self.listening = if listening { None } else { Some(field) };
            self.error = None;
            ui.memory_mut(|memory| memory.surrender_focus(response.id));
        }
    }

    fn battle_settings(&mut self, ui: &mut egui::Ui, jump: Option<usize>) {
        jump_here(ui, jump, 0);
        card(ui, |ui| {
            feature_header(ui, icons::CROSSHAIR, "长枪瞬切", &mut self.spear_enabled);
            if !self.spear_enabled {
                return;
            }
            feature_hint(ui, "按一次热键，攻击后切到物品位，再切回武器位。");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "瞬切热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Spear)
                });
                row(ui, "武器位（主键盘）", |ui| {
                    slot_field(ui, "weapon", &mut self.weapon)
                });
                row(ui, "切换位（主键盘）", |ui| {
                    slot_field(ui, "swap", &mut self.swap)
                });
                row(ui, "攻击键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Attack)
                });
                ui.add_space(5.0);
                ui.separator();
                row(ui, "动作延迟", |ui| {
                    if ui
                        .add_sized(field_size(), egui::Button::new("恢复默认"))
                        .clicked()
                    {
                        self.delays = DEFAULT_DELAYS;
                    }
                });
                for (index, (label, delay)) in
                    DELAY_FIELDS.into_iter().zip(&mut self.delays).enumerate()
                {
                    row(ui, label, |ui| {
                        let minimum = if matches!(index, 2 | 4) { 20 } else { 0 };
                        ui.add_sized(
                            field_size(),
                            egui::DragValue::new(delay)
                                .suffix(" ms")
                                .range(minimum..=u32::MAX),
                        );
                    });
                }
                row(ui, "切回武器后冷却", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.spear_cooldown_ms).suffix(" ms"),
                    )
                    .on_hover_text("整轮完成后暂不接受下一次触发，避免伤害尚未生效就开始下一轮。");
                });
            });
        });
        ui.add_space(12.0);
        jump_here(ui, jump, 1);
        card(ui, |ui| {
            feature_header(ui, icons::STACK, "双鞭", &mut self.whip_enabled);
            if !self.whip_enabled {
                return;
            }
            feature_hint(ui, "按住热键，从一鞭开始交替蓄力，松手停止。");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "双鞭热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Whip)
                });
                for (index, label) in ["一鞭位（主键盘）", "二鞭位（主键盘）"]
                    .into_iter()
                    .enumerate()
                {
                    row(ui, label, |ui| {
                        slot_field(ui, label, &mut self.whip_slots[index])
                    });
                }
                row(ui, "切槽后等待", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_equip_ms).suffix(" ms"),
                    )
                    .on_hover_text("两把鞭子共用此设置。松开数字键后等待，再按住左键蓄力。");
                });
                row(ui, "蓄力时间", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_charge_ms)
                            .range(1..=u32::MAX)
                            .suffix(" ms"),
                    );
                });
                row(ui, "松开后等待", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_wait_ms).suffix(" ms"),
                    );
                });
            });
        });
    }

    fn whip_no_slow_settings(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            feature_header(
                ui,
                icons::SPEEDOMETER,
                "卡鞭子无减速",
                &mut self.whip_no_slow_enabled,
            );
            if !self.whip_no_slow_enabled {
                return;
            }
            feature_hint(ui, "手持长枪，然后按一次热键。");
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::WhipNoSlow)
                });
                row(ui, "左轮位（主键盘）", |ui| {
                    slot_field(ui, "whip_no_slow_revolver", &mut self.revolver_slot)
                });
                for (label, duration_ms) in [
                    ("切左轮前蓄力", &mut self.whip_no_slow_charge_ms),
                    ("切左轮后等待", &mut self.revolver_wait_ms),
                ] {
                    row(ui, label, |ui| {
                        let mut seconds = f64::from(*duration_ms) / 1000.0;
                        if ui
                            .add_sized(
                                field_size(),
                                egui::DragValue::new(&mut seconds)
                                    .speed(0.01)
                                    .range(0.01..=60.0)
                                    .fixed_decimals(2)
                                    .suffix(" 秒"),
                            )
                            .changed()
                        {
                            *duration_ms = (seconds * 1000.0).round() as u32;
                        }
                    });
                }
            });
        });
    }

    fn gun_settings(&mut self, ui: &mut egui::Ui) {
        let was_open = self.gun_enabled;
        card(ui, |ui| {
            feature_header(ui, icons::REPEAT, "循环切枪", &mut self.gun_enabled);
            if !self.gun_enabled {
                return;
            }
            feature_hint(
                ui,
                "从第一把枪开始，每按一次热键开一枪，延迟后切到下一把，按顺序循环。",
            );
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "开枪热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Gun)
                });
                row(ui, "携带枪数", |ui| {
                    let count = self.gun_slots.len();
                    dropdown(ui, "gun_count", &format!("{count} 把"), FIELD_WIDTH, |ui| {
                        for n in 2..=SLOTS.len() {
                            let option = egui::Button::new(format!("{n} 把")).selected(n == count);
                            if ui
                                .add_sized([ui.available_width(), FIELD_HEIGHT], option)
                                .clicked()
                            {
                                guns::resize(&mut self.gun_slots, n);
                                ui.memory_mut(|mem| mem.close_popup());
                            }
                        }
                    });
                });
                row(ui, "开枪后切换延迟", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.gun_delay_ms)
                            .suffix(" ms")
                            .range(0..=60_000),
                    );
                });
                row(ui, "循环冷却", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.gun_cooldown_ms)
                            .suffix(" ms")
                            .range(0..=60_000),
                    )
                    .on_hover_text("每次完成切枪动作后，等待这段时间再接受下一次自动攻击。");
                });
                option_switch(ui, "按住热键自动攻击并循环切枪", &mut self.gun_auto_attack);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("枪位顺序");
                    ui.label(
                        RichText::new("主键盘数字 · 选择已用枪位可交换顺序")
                            .size(13.)
                            .color(MUTED),
                    );
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.;
                    let count = self.gun_slots.len();
                    let width = ((ui.available_width() - (count - 1) as f32 * 22.) / count as f32)
                        .min(110.)
                        .floor();
                    for i in 0..count {
                        if i != 0 {
                            ui.add_sized(
                                [16., FIELD_HEIGHT],
                                egui::Label::new(
                                    RichText::new(icons::ARROW_RIGHT)
                                        .font(icon_font(15.))
                                        .color(MUTED),
                                ),
                            );
                        }
                        let mut slot = self.gun_slots[i];
                        slot_dropdown(ui, &format!("gun_slot_{i}"), &mut slot, width);
                        if slot != self.gun_slots[i] {
                            guns::assign(&mut self.gun_slots, i, slot);
                        }
                    }
                });
            });
            ui.label(
                RichText::new("手动点击左键、切出游戏或显示系统光标时，取消切换并重置顺序。")
                    .size(13.)
                    .color(MUTED),
            );
        });
        if !was_open && self.gun_enabled {
            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
        }
    }

    fn whip_switch_settings(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            feature_header(
                ui,
                icons::ARROW_U_UP_LEFT,
                "鞭子瞬切",
                &mut self.whip_switch_enabled,
            );
            if !self.whip_switch_enabled {
                return;
            }
            feature_hint(ui, "先装备鞭子，再按住热键循环。");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "鞭子瞬切热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::WhipSwitch)
                });
                row(ui, "鞭子武器位（主键盘）", |ui| {
                    slot_field(ui, "whip_switch_weapon", &mut self.whip_switch_slots[0])
                });
                row(ui, "物品位（主键盘）", |ui| {
                    slot_field(ui, "whip_switch_item", &mut self.whip_switch_slots[1])
                });
                row(ui, "蓄力时间", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_switch_charge_ms)
                            .range(1..=u32::MAX)
                            .suffix(" ms"),
                    );
                });
                row(ui, "伤害生效等待", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_switch_recovery_ms).suffix(" ms"),
                    );
                });
                row(ui, "切换位到切回间隔", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_switch_return_ms).suffix(" ms"),
                    )
                    .on_hover_text("从松开切换位数字键开始，到按下武器位数字键为止。");
                });
                row(ui, "切回武器后冷却", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.whip_switch_cooldown_ms).suffix(" ms"),
                    )
                    .on_hover_text("本轮切回武器后等待，再开始下一轮；松开热键也会完成当前轮次。");
                });
            });
        });
    }

    fn flight_settings(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            feature_header(ui, icons::ROCKET_LAUNCH, "快速飞", &mut self.quick_enabled);
            if !self.quick_enabled {
                return;
            }
            feature_hint(ui, "按热键起飞。按住左键或长按空格接管，松开结束。");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "快速飞热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Quick)
                });
                row(ui, "喷包位（主键盘）", |ui| {
                    slot_field(ui, "jet", &mut self.jet_slot)
                });
                row(ui, "切到喷包后等待左键", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.jet_equip_delay_ms).suffix(" ms"),
                    );
                });
                row(ui, "按住左键后等待跳跃", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.jet_delay_ms).suffix(" ms"),
                    );
                });
                option_switch(ui, "起飞时抱人", &mut self.quick_carry_enabled);
                if self.quick_carry_enabled {
                    row(ui, "抱人键", |ui| {
                        self.hotkey_button(ui, HotkeyField::Carry)
                    });
                }
                option_switch(ui, "自动左右飞，持续到接管结束", &mut self.quick_auto_side);
                if self.quick_auto_side {
                    ui.separator();
                    row(ui, RichText::new("起飞分段速度").strong(), |ui| {
                        if ui
                            .add_sized(
                                field_size(),
                                egui::Button::new(icon_text(icons::PLUS, "添加分段", TEXT)),
                            )
                            .clicked()
                        {
                            let after_ms = self
                                .side_segments
                                .last()
                                .map_or(3000, |s| s.after_ms.saturating_add(1000));
                            self.side_segments.push(flight::SideSegment {
                                after_ms,
                                duration_ms: 400,
                            });
                        }
                    });
                    let mut remove_segment = None;
                    for (index, segment) in self.side_segments.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.;
                            let width = ((ui.available_width() - 142.) / 2.).floor().min(164.);
                            ui.label("起飞后");
                            ui.add_sized(
                                [width, FIELD_HEIGHT],
                                egui::DragValue::new(&mut segment.after_ms).suffix(" ms"),
                            );
                            ui.label("每边");
                            ui.add_sized(
                                [width, FIELD_HEIGHT],
                                egui::DragValue::new(&mut segment.duration_ms).suffix(" ms"),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if title_bar_button(
                                        ui,
                                        icons::TRASH,
                                        "移除此分段",
                                        Color32::from_rgb(148, 57, 68),
                                    ) {
                                        remove_segment = Some(index);
                                    }
                                },
                            );
                        });
                    }
                    if let Some(index) = remove_segment {
                        self.side_segments.remove(index);
                    }
                }
            });
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            feature_header(
                ui,
                icons::ARROWS_LEFT_RIGHT,
                "左右飞",
                &mut self.side_enabled,
            );
            if !self.side_enabled {
                return;
            }
            feature_hint(
                ui,
                if self.side_toggle_mode {
                    "按下热键开始交替按 A 和 D，再按一次停止。"
                } else {
                    "按住热键交替按 A 和 D，松手停止。"
                },
            );
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "左右飞热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Side)
                });
                row_with_width(ui, "启动方式", 186., |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.;
                        ui.spacing_mut().button_padding.x = 5.;
                        for (mode, label) in [(false, "按住开启"), (true, "按下切换")] {
                            let selected = self.side_toggle_mode == mode;
                            let button =
                                egui::Button::new(RichText::new(label).color(if selected {
                                    ACCENT
                                } else {
                                    MUTED
                                }))
                                .selected(selected)
                                .rounding(7.0);
                            if ui.add_sized([91., FIELD_HEIGHT], button).clicked() {
                                self.side_toggle_mode = mode;
                            }
                        }
                    });
                });
                row(ui, "每边持续时间", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.side_ms)
                            .suffix(" ms")
                            .range(1..=u32::MAX),
                    );
                });
                row(ui, "随机增加上限", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.side_random_max_ms).suffix(" ms"),
                    )
                    .on_hover_text("每次按 A 或 D 时各自重新抽取 0 至上限毫秒，设为 0 关闭。");
                });
            });
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            feature_header(
                ui,
                icons::ARROWS_CLOCKWISE,
                "转圈圈",
                &mut self.spin_enabled,
            );
            if !self.spin_enabled {
                return;
            }
            feature_hint(ui, "按住热键持续向右转。每次移动的像素越多，转得越快。");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.worker.is_none(), |ui| {
                row(ui, "转圈圈热键", |ui| {
                    self.hotkey_button(ui, HotkeyField::Spin)
                });
                row(ui, "每次移动像素", |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(&mut self.spin_pixels)
                            .range(1..=1000)
                            .suffix(" px"),
                    );
                });
            });
        });
    }

    fn config_backup_card(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_title(ui, icons::ARROWS_LEFT_RIGHT, "配置导入导出");
            ui.horizontal(|ui| {
                if ui.button("复制配置 JSON").clicked() {
                    let backup = ConfigBackup {
                        format_version: CONFIG_FORMAT_VERSION,
                        settings: self.saved_settings(),
                        multi_instance_directory: self
                            .effective_game_directory()
                            .map(|(path, _)| path.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    };
                    self.config_status = Some(match serde_json::to_string_pretty(&backup) {
                        Ok(json) => {
                            ui.ctx().copy_text(json);
                            "配置 JSON 已复制到剪贴板。".into()
                        }
                        Err(error) => format!("导出配置失败：{error}"),
                    });
                }
                if self.config_import.is_none()
                    && ui
                        .add_enabled(self.worker.is_none(), egui::Button::new("导入 JSON"))
                        .clicked()
                {
                    self.listening = None;
                    self.config_status = None;
                    self.config_import = Some(String::new());
                }
            });
            if self.worker.is_some() {
                ui.colored_label(MUTED, "停止热键后即可导入配置。");
            }
            let mut apply = false;
            let mut cancel = false;
            if let Some(json) = &mut self.config_import {
                ui.colored_label(
                    MUTED,
                    "导入延迟、分段和转圈速度，保留热键、物品位、开关和游戏路径。",
                );
                ui.add(
                    egui::TextEdit::multiline(json)
                        .hint_text("在这里粘贴配置 JSON")
                        .margin(egui::Margin::symmetric(12.0, 10.0))
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal(|ui| {
                    apply = ui
                        .add_enabled(
                            self.worker.is_none() && !json.trim().is_empty(),
                            egui::Button::new("导入功能参数"),
                        )
                        .clicked();
                    cancel = ui.button("取消").clicked();
                });
            }
            if cancel {
                self.config_import = None;
                self.config_status = None;
            } else if apply {
                let parsed = serde_json::from_str::<ConfigBackup>(
                    self.config_import.as_deref().unwrap_or_default().trim(),
                );
                self.config_status = Some(match parsed {
                    Ok(backup) if backup.format_version == CONFIG_FORMAT_VERSION => {
                        self.apply_feature_parameters(&backup.settings);
                        self.config_import = None;
                        "功能参数已导入。".into()
                    }
                    Ok(backup) => format!("不支持配置格式版本 {}。", backup.format_version),
                    Err(error) => format!("无法读取配置 JSON：{error}"),
                });
            }
            if let Some(status) = &self.config_status {
                ui.label(status);
            }
        });
    }

    fn effective_game_directory(&self) -> Option<(PathBuf, &'static str)> {
        let remembered = self.remembered_game_directory.lock().unwrap().clone();
        game_install::effective_directory(
            self.custom_game_directory.as_deref(),
            remembered.as_deref(),
            self.detected_game_install.as_ref(),
            &self.target_path,
        )
        .map(|(path, source)| (path.to_path_buf(), source))
    }

    fn game_directory_card(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            row_with_width(
                ui,
                section_label(icons::FOLDER_OPEN, "游戏目录"),
                215.,
                |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add_sized([89., FIELD_HEIGHT], egui::Button::new("自动定位"))
                            .clicked()
                        {
                            self.custom_game_directory = None;
                            if let Some(directory) = game_install::running_directory() {
                                *self.remembered_game_directory.lock().unwrap() = Some(directory);
                            }
                            self.detected_game_install = game_install::detect_offline();
                            self.game_directory_error = None;
                        }
                        if ui
                            .add_sized([116., FIELD_HEIGHT], egui::Button::new("自定义路径…"))
                            .clicked()
                        {
                            match game_install::choose_folder() {
                                Ok(Some(directory)) => {
                                    match game_install::normalize_game_directory(&directory) {
                                        Ok(directory) => {
                                            self.custom_game_directory = Some(directory);
                                            self.game_directory_error = None;
                                        }
                                        Err(error) => {
                                            self.game_directory_error = Some(error.to_string())
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    self.game_directory_error =
                                        Some(format!("无法打开目录选择器：{error}"));
                                }
                            }
                        }
                    });
                },
            );
            if self.custom_game_directory.is_some() {
                ui.colored_label(MUTED, "点「自动定位」可清除自定义路径");
            }
            if let Some((path, source)) = self.effective_game_directory() {
                ui.label(path.to_string_lossy());
                ui.colored_label(MUTED, format!("来源：{source}"));
            } else {
                ui.colored_label(MUTED, "未找到游戏目录，请使用「自定义路径…」选择。");
            }
            if let Some(error) = &self.game_directory_error {
                ui.colored_label(Color32::LIGHT_RED, error);
            }
        });
    }

    fn crosshair_settings(&mut self, ui: &mut egui::Ui) {
        use crosshair::Style;
        let was_open = self.crosshair.settings.enabled;
        card(ui, |ui| {
            feature_header(
                ui,
                icons::CROSSHAIR_SIMPLE,
                "屏幕准心",
                &mut self.crosshair.settings.enabled,
            );
            if !self.crosshair.settings.enabled {
                return;
            }
            feature_hint(
                ui,
                if self.target_path.is_empty() {
                    "请先在上方选择目标窗口。"
                } else {
                    "目标窗口在前台时显示，自动对准画面中心，忽略标题栏。无需启动热键。"
                },
            );
            let landscape = self.landscape_texture(ui).id();
            let crosshair = &mut self.crosshair;
            let image_size = crosshair.image_size();
            let settings = &mut crosshair.settings;
            let preview_h = if settings.style == Style::Png {
                204.
            } else {
                162.
            };
            let preview_w = (ui.available_width() * 0.34).clamp(140., 265.);
            let mut select_png = false;
            ui.horizontal_top(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(preview_w, preview_h), egui::Sense::hover());
                let half = preview_w / (8. * rect.height());
                let uv = egui::Rect::from_min_max(
                    egui::pos2(0.67 - half, 0.),
                    egui::pos2(0.67 + half, 1.),
                );
                egui::Image::new((landscape, rect.size()))
                    .uv(uv)
                    .rounding(9.)
                    .paint_at(ui, rect);
                ui.painter()
                    .rect_stroke(rect, 9., Stroke::new(1.0_f32, BORDER));
                let badge =
                    egui::Rect::from_min_size(rect.min + egui::vec2(8., 8.), egui::vec2(46., 22.));
                ui.painter()
                    .rect_filled(badge, 6., Color32::from_black_alpha(140));
                ui.painter().text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    "预览",
                    egui::FontId::proportional(12.),
                    TEXT,
                );
                if let Some(texture) = &crosshair.preview {
                    let size = texture.size_vec2();
                    let area = egui::Rect::from_center_size(
                        rect.center(),
                        size / ui.ctx().pixels_per_point(),
                    );
                    ui.painter().with_clip_rect(rect.shrink(3.)).image(
                        texture.id(),
                        area,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                        Color32::from_white_alpha((u16::from(settings.opacity) * 255 / 100) as u8),
                    );
                }
                ui.add_space(10.);
                ui.vertical(|ui| {
                    let styles = [
                        (Style::Cross, "十字"),
                        (Style::Dot, "圆点"),
                        (Style::Png, "PNG 图片"),
                    ];
                    ui.horizontal(|ui| {
                        let w = ((ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.)
                            .floor();
                        for (value, label) in styles {
                            let selected = value == settings.style;
                            let button = if selected {
                                egui::Button::new(RichText::new(label).color(ACCENT))
                                    .fill(CONTROL_ACTIVE)
                                    .stroke(Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.5)))
                            } else {
                                egui::Button::new(label)
                            };
                            if ui.add_sized([w, FIELD_HEIGHT], button).clicked() {
                                settings.style = value;
                            }
                        }
                    });
                    row_with_width(ui, "不透明度", 204., |ui| {
                        ui.spacing_mut().slider_width = 140.;
                        ui.add_sized(
                            [204., FIELD_HEIGHT],
                            egui::Slider::new(&mut settings.opacity, 0..=100).suffix("%"),
                        );
                    });
                    if settings.style == Style::Png {
                        row(ui, "准心图片", |ui| {
                            select_png = ui
                                .add_sized(field_size(), egui::Button::new("选择 PNG…"))
                                .clicked();
                        });
                        row_with_width(ui, "图片缩放", 212., |ui| {
                            ui.spacing_mut().slider_width = 140.;
                            ui.add_sized(
                                [212., FIELD_HEIGHT],
                                egui::Slider::new(
                                    &mut settings.image_scale,
                                    crosshair::IMAGE_SCALE,
                                )
                                .suffix("%")
                                .step_by(1.)
                                .smart_aim(false),
                            );
                        });
                        let label = image_size
                            .map(|original| {
                                let (w, h) = crosshair::scaled_size(original, settings.image_scale);
                                format!("{w} × {h} px")
                            })
                            .unwrap_or_else(|| "尚未选择图片".into());
                        row_with_width(ui, RichText::new(label).color(MUTED), 116., |ui| {
                            if ui
                                .add_sized([116., FIELD_HEIGHT], egui::Button::new("恢复 100%"))
                                .clicked()
                            {
                                settings.image_scale = 100;
                            }
                        });
                    } else {
                        row(ui, "大小", |ui| {
                            ui.add_sized(
                                field_size(),
                                egui::DragValue::new(&mut settings.size)
                                    .range(2..=96)
                                    .suffix(" px"),
                            );
                        });
                        row(ui, "颜色", |ui| {
                            ui.horizontal(|ui| {
                                let [r, g, b] = settings.color;
                                ui.add_sized(
                                    [106., FIELD_HEIGHT],
                                    egui::Label::new(format!("#{r:02X}{g:02X}{b:02X}")),
                                );
                                ui.spacing_mut().interact_size = egui::vec2(40., FIELD_HEIGHT);
                                ui.color_edit_button_srgb(&mut settings.color)
                                    .on_hover_text("点击选择准心颜色");
                            });
                        });
                    }
                });
            });
            if select_png {
                match game_install::choose_png() {
                    Ok(Some(path)) => crosshair.import(path),
                    Err(e) => crosshair.error = Some(format!("无法打开图片选择器。{e}")),
                    Ok(None) => {}
                }
            }
            if crosshair.settings.style == Style::Png {
                if let Some(path) = &crosshair.settings.image_path {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("当前图片  {name}"))
                                .color(MUTED)
                                .size(13.),
                        )
                        .truncate(),
                    )
                    .on_hover_text(path.display().to_string());
                } else {
                    ui.colored_label(MUTED, "请选择不超过 2048 × 2048 的 PNG，建议使用透明背景。");
                }
            }
            if let Some(error) = &crosshair.error {
                ui.colored_label(Color32::LIGHT_RED, error);
            }
        });
        if !was_open && self.crosshair.settings.enabled {
            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
        }
    }

    fn multi_instance_page(&mut self, ui: &mut egui::Ui) {
        self.game_directory_card(ui);
        let directory = self.effective_game_directory().map(|(path, _)| path);
        if directory.is_some() {
            ui.add_space(12.0);
        }
        self.multi_instance.show(ui, directory.as_deref());
    }

    fn set_discard(&mut self, enabled: bool) {
        if enabled {
            if let Some(occupied_by) = self.g_owner() {
                self.hotkey_conflict = Some(HotkeyConflict {
                    destination: HotkeyField::Discard,
                    occupied_by,
                    binding: Binding::new(discard::VK_G, "G"),
                });
                return;
            }
        }
        self.discard.enabled = enabled;
    }

    fn discard_options(&mut self, ui: &mut egui::Ui) {
        let mut enabled = self.discard.enabled;
        let locked = self.worker.is_some() && self.g_owner().is_some();
        ui.add_enabled_ui(!locked, |ui| {
            feature_header(ui, icons::TRASH, "一键丢弃", &mut enabled);
        });
        if enabled != self.discard.enabled {
            self.set_discard(enabled);
        }
        if locked {
            feature_description(ui, "G 已被占用，请先停止热键再调整。");
        }
        if !self.discard.enabled {
            return;
        }
        feature_hint(
            ui,
            "按下 G 立即丢弃当前物品。长按达标后再依次丢弃 1～7 格，松手也会完成本轮。",
        );
        ui.add_enabled_ui(self.worker.is_none(), |ui| {
            for (label, value, range) in [
                ("长按 G 触发时间", &mut self.discard.hold_ms, 1..=60_000),
                ("按键间隔", &mut self.discard.interval_ms, 2..=1000),
            ] {
                row(ui, label, |ui| {
                    ui.add_sized(
                        field_size(),
                        egui::DragValue::new(value).suffix(" ms").range(range),
                    );
                });
            }
        });
    }

    fn startup_options(&mut self, ui: &mut egui::Ui) {
        let status = self
            .startup_status
            .get_or_insert_with(|| startup::apply(None));
        let mut refresh = false;
        let mut change = None;
        match status {
            Ok(state) => {
                let was_enabled = *state != startup::Status::Off;
                let mut enabled = was_enabled;
                feature_header(ui, icons::POWER, "开机自启", &mut enabled);
                if enabled != was_enabled {
                    change = Some(enabled);
                }
                if *state == startup::Status::OtherPath {
                    row(ui, "自启项指向其他路径", |ui| {
                        if ui
                            .add_sized(field_size(), egui::Button::new("改用当前版本"))
                            .clicked()
                        {
                            change = Some(true);
                        }
                    });
                } else {
                    feature_description(
                        ui,
                        "当前用户登录 Windows 后，自动以管理员权限启动工具箱。",
                    );
                }
            }
            Err(message) => {
                row(ui, section_label(icons::POWER, "开机自启"), |ui| {
                    refresh = ui
                        .add_sized(field_size(), egui::Button::new("重新读取"))
                        .clicked();
                });
                ui.colored_label(CORAL, message.as_str());
            }
        }
        if refresh || change.is_some() {
            *status = startup::apply(change);
            ui.ctx().request_repaint();
        }
        ui.separator();
        feature_header(
            ui,
            icons::LIGHTNING,
            "启动软件时自动开启热键",
            &mut self.auto_start_hotkeys,
        );
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        if !INPUT_TEST
            && self.online_manifest.is_none()
            && self.update_receiver.is_none()
            && self.update_status.is_none()
        {
            self.fetch_online_manifest();
        }
        let refresh = Duration::from_secs(1);
        if self
            .apps_refreshed
            .is_none_or(|instant| instant.elapsed() >= refresh)
        {
            self.running_apps = processes::running_apps();
            if self.target_title.is_empty() {
                if let Some(app) = self
                    .running_apps
                    .iter()
                    .find(|app| processes::same_path(&app.path, &self.target_path))
                {
                    self.target_title.clone_from(&app.title);
                }
            }
            self.apps_refreshed = Some(Instant::now());
        }
        ui.ctx().request_repaint_after(refresh);
        card(ui, |ui| {
            let current = self
                .running_apps
                .iter()
                .find(|app| processes::same_path(&app.path, &self.target_path))
                .map(|app| app.title.as_str())
                .unwrap_or_else(|| {
                    if self.target_path.is_empty() {
                        "选择窗口"
                    } else if self.target_title.is_empty() {
                        "已选择的窗口未打开"
                    } else {
                        &self.target_title
                    }
                })
                .to_owned();
            row_with_width(
                ui,
                section_label(icons::DESKTOP, "目标窗口"),
                WINDOW_FIELD_WIDTH,
                |ui| {
                    ui.add_enabled_ui(self.worker.is_none(), |ui| {
                        dropdown(ui, "target_window", &current, WINDOW_FIELD_WIDTH, |ui| {
                            if self.running_apps.is_empty() {
                                ui.colored_label(MUTED, "没有可选的窗口");
                            }
                            egui::ScrollArea::vertical()
                                .max_height(270.0)
                                .show(ui, |ui| {
                                    for app in &self.running_apps {
                                        let selected =
                                            processes::same_path(&app.path, &self.target_path);
                                        let button = egui::Button::new(&app.title)
                                            .selected(selected)
                                            .truncate();
                                        if ui
                                            .add_sized([ui.available_width(), FIELD_HEIGHT], button)
                                            .on_hover_text(&app.title)
                                            .clicked()
                                        {
                                            self.target_path.clone_from(&app.path);
                                            self.target_title.clone_from(&app.title);
                                            self.error = None;
                                            ui.memory_mut(|mem| mem.close_popup());
                                        }
                                    }
                                });
                        });
                    });
                },
            );
            ui.colored_label(
                MUTED,
                "仅在目标窗口位于前台时生效。游戏退出后自动等待，重新进入时恢复热键。",
            );
            if self.worker.is_some() {
                ui.colored_label(MUTED, "停止热键后可以更换运行进程。");
            }
        });
        ui.add_space(12.0);
        self.game_directory_card(ui);
        ui.add_space(12.0);
        card(ui, |ui| {
            feature_header(ui, icons::MONITOR, "功能悬浮窗", &mut self.overlay_enabled);
            if !self.overlay_enabled {
                return;
            }
            feature_hint(
                ui,
                "启动热键后，调出游戏光标，按住悬浮窗顶部拖动，松手自动记住位置。",
            );
            let mut layout = self.overlay_layout.get();
            row(ui, "悬浮窗位置", |ui| {
                if ui
                    .add_sized(field_size(), egui::Button::new("恢复默认位置"))
                    .clicked()
                {
                    layout.position = None;
                }
            });
            let count = layout.items.count_ones();
            row(ui, "显示项目与顺序", |ui| {
                let action = if self.editing_overlay_items {
                    "收起"
                } else {
                    "编辑"
                };
                if ui
                    .add_sized(
                        field_size(),
                        egui::Button::new(format!(
                            "{action}  {count} / {}",
                            overlay::FEATURES.len()
                        )),
                    )
                    .clicked()
                {
                    self.editing_overlay_items = !self.editing_overlay_items;
                }
            });
            if self.editing_overlay_items {
                ui.add_space(4.);
                egui::Frame::none()
                    .fill(INPUT_BACKGROUND)
                    .rounding(10.)
                    .inner_margin(12.)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("全选").clicked() {
                                layout.items = overlay::ALL_ITEMS;
                            }
                            if ui.button("清空").clicked() {
                                layout.items = 0;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("恢复默认顺序").clicked() {
                                        layout.order = overlay::Order::default();
                                    }
                                },
                            );
                        });
                        ui.label(
                            RichText::new(
                                "拖动左侧手柄排序，勾选要显示的功能。隐藏项目不影响热键。",
                            )
                            .size(13.)
                            .color(MUTED),
                        );
                        ui.add_space(6.);
                        overlay_item_editor(ui, &mut layout);
                    });
            }
            if layout.items == 0 {
                feature_hint(ui, "未选择项目，悬浮窗已隐藏。");
            }
            self.overlay_layout.set(layout);
            option_switch(ui, "在悬浮窗显示功能开关", &mut self.overlay_switches);
            if self.overlay_switches {
                feature_hint(
                    ui,
                    "游戏光标可见时，左键点击右侧开关。未绑定热键的功能需先在主界面设置。",
                );
            }
            row_with_width(ui, "不透明度", 204., |ui| {
                ui.spacing_mut().slider_width = 140.;
                ui.add_sized(
                    [204., FIELD_HEIGHT],
                    egui::Slider::new(&mut self.overlay_opacity, 20..=100).suffix("%"),
                );
            });
        });
        ui.add_space(12.0);
        self.crosshair_settings(ui);
        ui.add_space(12.0);
        card(ui, |ui| self.startup_options(ui));
        ui.add_space(12.0);
        card(ui, |ui| {
            row(ui, section_label(icons::PULSE, "输入诊断"), |ui| {
                if ui
                    .add_sized(field_size(), egui::Button::new("复制日志路径"))
                    .clicked()
                {
                    ui.ctx()
                        .copy_text(diagnostics::path().to_string_lossy().into_owned());
                }
            });
            ui.colored_label(
                MUTED,
                if diagnostics::failed() {
                    "无法写入诊断日志，请检查本机日志目录的写入权限。"
                } else {
                    "启动热键后记录 ≥ 50 ms 的异常耗时，不记录按键内容或鼠标坐标。"
                },
            );
        });
        ui.add_space(12.0);
        self.config_backup_card(ui);
        ui.add_space(12.0);
        card(ui, |ui| {
            row(ui, section_label(icons::CLOUD, "交流群"), |ui| {
                let mut label = egui::text::LayoutJob::default();
                label.append(
                    icons::CLOUD,
                    0.0,
                    egui::TextFormat::simple(icon_font(14.0), ACCENT),
                );
                label.append(
                    "云朵收容所",
                    7.0,
                    egui::TextFormat::simple(egui::FontId::proportional(14.0), TEXT),
                );
                if ui
                    .add_sized(field_size(), egui::Button::new(label))
                    .on_hover_text("打开 QQ 群邀请")
                    .clicked()
                {
                    ui.ctx()
                        .open_url(egui::OpenUrl::new_tab("https://qm.qq.com/q/4zfRCMtFWM"));
                }
            });
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(section_label(icons::CLOUD_ARROW_DOWN, "在线更新与日志"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("检查更新").clicked() {
                        self.fetch_online_manifest();
                    }
                    egui::ComboBox::from_id_salt("update_source")
                        .selected_text(if self.update_mirror {
                            "镜像源"
                        } else {
                            "官方源"
                        })
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(!self.update_mirror, "官方源").clicked() {
                                self.update_mirror = false;
                                self.fetch_online_manifest();
                            }
                            if ui.selectable_label(self.update_mirror, "镜像源").clicked() {
                                self.update_mirror = true;
                                self.fetch_online_manifest();
                            }
                        });
                });
            });
            ui.add_space(8.0);
            if let Some(status) = &self.update_status {
                ui.label(status);
            }
            if let Some(status) = &self.download_status {
                ui.label(status);
            }
            if let Some(manifest) = self.online_manifest.clone() {
                let newer = updates::is_newer(&manifest.version, CURRENT_VERSION);
                ui.label(if newer {
                    format!(
                        "发现新版本 v{}（当前 v{}）",
                        manifest.version, CURRENT_VERSION
                    )
                } else {
                    format!("当前版本 v{} 已是最新版本", CURRENT_VERSION)
                });
                if newer {
                    ui.horizontal(|ui| {
                        let downloading = self.download_receiver.is_some();
                        let label = if self.update_installed {
                            "已安装新版"
                        } else if downloading {
                            "正在下载…"
                        } else {
                            "更新并重启工具箱"
                        };
                        if ui
                            .add_enabled(
                                !downloading && !self.update_installed,
                                egui::Button::new(RichText::new(label).color(ACCENT_TEXT))
                                    .fill(ACCENT),
                            )
                            .clicked()
                        {
                            self.download_update(manifest.clone(), ui.ctx());
                        }
                        ui.hyperlink_to("版本详情", &manifest.release_url);
                    });
                }
                ui.add_space(6.0);
                for entry in &manifest.changelog {
                    ui.label(format!("• {entry}"));
                }
            }
            ui.add_space(8.0);
            self.old_version_controls(ui);
        });
    }
}

fn restore_binding(saved: u32, default: Binding, used: &[u32], reserve_space: bool) -> Binding {
    if saved == 0 {
        return Binding::UNBOUND;
    }
    [
        saved,
        default.code,
        0x78,
        0x79,
        0x7a,
        0x7b,
        0x7c,
        0x7d,
        0x77,
        0x74,
    ]
    .into_iter()
    .filter(|code| *code != 1 && (!reserve_space || *code != 0x20) && !used.contains(code))
    .find_map(Binding::from_code)
    .expect("at least one function key is unassigned")
}

impl App {
    fn saved_settings(&self) -> SavedSettings {
        SavedSettings {
            auto_start_hotkeys: self.auto_start_hotkeys,
            ignore_startup_cleanup: self.ignore_startup_cleanup,
            pickup: self.pickup.code,
            pickup_enabled: self.pickup_enabled,
            f_repeat_enabled: self.f_repeat_enabled,
            pickup_interval_ms: self.pickup_interval_ms,
            discard: Some(self.discard),
            spear: self.spear.code,
            spear_enabled: self.spear_enabled,
            weapon: self.weapon,
            swap: self.swap,
            attack: self.attack.code,
            delays: self.delays,
            spear_cooldown_ms: self.spear_cooldown_ms,
            flight: SavedFlight {
                quick: self.quick.code,
                quick_enabled: self.quick_enabled,
                jet_slot: self.jet_slot,
                jet_equip_delay_ms: self.jet_equip_delay_ms,
                jet_delay_ms: self.jet_delay_ms,
                quick_carry_enabled: self.quick_carry_enabled,
                quick_carry_key: self.quick_carry_key.code,
                side: self.side.code,
                side_enabled: self.side_enabled,
                side_ms: self.side_ms,
                side_segments: self.side_segments.clone(),
                side_random_max_ms: self.side_random_max_ms,
                side_toggle_mode: self.side_toggle_mode,
                quick_auto_side: self.quick_auto_side,
            },
            whip: SavedWhip {
                key: self.whip.code,
                enabled: self.whip_enabled,
                slots: self.whip_slots,
                charge_ms: self.whip_charge_ms,
                wait_ms: self.whip_wait_ms,
            },
            whip_equip_ms: self.whip_equip_ms,
            whip_switch: SavedWhip {
                key: self.whip_switch.code,
                enabled: self.whip_switch_enabled,
                slots: self.whip_switch_slots,
                charge_ms: self.whip_switch_charge_ms,
                wait_ms: self.whip_switch_recovery_ms,
            },
            whip_switch_cooldown_ms: self.whip_switch_cooldown_ms,
            whip_switch_return_ms: self.whip_switch_return_ms,
            spin: SavedSpin {
                key: self.spin.code,
                enabled: self.spin_enabled,
                pixels: self.spin_pixels,
            },
            whip_no_slow: SavedWhipNoSlow {
                key: self.whip_no_slow.code,
                enabled: self.whip_no_slow_enabled,
                slot: self.revolver_slot,
                charge_ms: self.whip_no_slow_charge_ms,
                revolver_wait_ms: self.revolver_wait_ms,
            },
            gun_cycle: Some(SavedGuns {
                key: self.gun_key.code,
                enabled: self.gun_enabled,
                slots: self.gun_slots.clone(),
                delay_ms: self.gun_delay_ms,
                cooldown_ms: self.gun_cooldown_ms,
                auto_attack: self.gun_auto_attack,
            }),
            update_mirror: self.update_mirror,
            target_path: self.target_path.clone(),
            target_title: self.target_title.clone(),
            custom_game_directory: self.custom_game_directory.clone(),
            remembered_game_directory: self.remembered_game_directory.lock().unwrap().clone(),
            overlay_enabled: self.overlay_enabled,
            overlay_switches: self.overlay_switches,
            overlay_opacity: self.overlay_opacity,
            overlay_layout: self.overlay_layout.get(),
            crosshair: self.crosshair.settings.clone(),
        }
    }
}

fn show_old_version_list(ui: &mut egui::Ui, paths: &[std::path::PathBuf]) {
    ui.label(format!("当前程序目录找到 {} 个旧版 EXE。", paths.len()));
    egui::ScrollArea::vertical()
        .id_salt("old-executables")
        .max_height(110.0)
        .show(ui, |ui| {
            for path in paths {
                ui.label(path.file_name().unwrap_or_default().to_string_lossy());
            }
        });
}

fn window_controls(ui: &mut egui::Ui, enabled: bool) {
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
    ui.add_enabled_ui(enabled, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let close_hover = Color32::from_rgb(193, 62, 78);
        if title_bar_button(ui, icons::X, "退出工具箱", close_hover) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        let (icon, label) = if maximized {
            (icons::COPY, "还原窗口")
        } else {
            (icons::SQUARE, "最大化")
        };
        if title_bar_button(ui, icon, label, CONTROL) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        if title_bar_button(ui, icons::MINUS, "最小化到任务栏", CONTROL) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    });
}

fn handle_window_drag(response: egui::Response) {
    let ctx = &response.ctx;
    if response.double_clicked_by(egui::PointerButton::Primary) {
        let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    } else if response.drag_started_by(egui::PointerButton::Primary) {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

fn title_bar_button(ui: &mut egui::Ui, icon: &str, label: &str, hover: Color32) -> bool {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.hovered.bg_stroke = Stroke::NONE;
        widgets.hovered.weak_bg_fill = hover;
        widgets.active.weak_bg_fill = hover.gamma_multiply(0.8);
        ui.add_sized(
            [38.0, 32.0],
            egui::Button::new(RichText::new(icon).font(icon_font(16.0)).color(TEXT)),
        )
        .on_hover_text(label)
        .clicked()
    })
    .inner
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.sync_overlay();
        eframe::set_value(storage, SETTINGS_KEY, &self.saved_settings());
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(2)
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl App {
    fn draw(&mut self, ctx: &egui::Context) {
        if self.page != Page::Settings {
            self.startup_status = None;
        }
        self.sync_overlay();
        if self
            .tray
            .as_ref()
            .is_some_and(tray::Tray::take_stop_request)
        {
            self.stop();
        }
        if self
            .tray
            .as_ref()
            .is_some_and(tray::Tray::take_update_request)
        {
            self.page = Page::Settings;
            self.fetch_online_manifest();
        }
        let consumed_click = self.capture_hotkey(ctx);
        let confirming_hotkey = self.hotkey_conflict.is_some();
        if let Some(receiver) = &self.download_receiver {
            match receiver.try_recv() {
                Ok(Ok(installed)) => {
                    self.update_installed = true;
                    self.download_receiver = None;
                    match instance::launch_update(&installed.path) {
                        Ok(()) => {
                            self.stop();
                            self.download_status = Some("已安装新版，正在重启工具箱…".into());
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            ctx.request_repaint();
                            return;
                        }
                        Err(error) => {
                            self.download_status = Some(format!(
                                "新版已安装，但自动启动失败（{error}）。请完全退出后从原入口打开。"
                            ));
                        }
                    }
                }
                Ok(Err(error)) => {
                    self.download_status = Some(format!("更新失败：{error}"));
                    self.download_receiver = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.download_status = Some("下载失败：下载任务已退出。".into());
                    self.download_receiver = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        if let Some(receiver) = &self.update_receiver {
            match receiver.try_recv() {
                Ok(Ok(manifest)) => {
                    if std::mem::take(&mut self.checking_startup_update)
                        && updates::is_newer(&manifest.version, CURRENT_VERSION)
                    {
                        self.listening = None;
                        self.startup_update_notice = Some(manifest.clone());
                    }
                    self.update_status = None;
                    self.online_manifest = Some(manifest);
                    self.update_receiver = None;
                }
                Ok(Err(error)) => {
                    self.checking_startup_update = false;
                    self.update_status = Some(format!("在线获取失败：{error}"));
                    self.update_receiver = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.checking_startup_update = false;
                    self.update_status = Some("在线获取失败：网络请求已退出。".into());
                    self.update_receiver = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        }
        if let Some(worker) = &self.worker {
            match worker.events.try_recv() {
                Ok(WorkerEvent::Ready) => self.running = true,
                Ok(WorkerEvent::Failed(error)) => {
                    self.stop();
                    self.error = Some(error);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.stop();
                    self.error = Some("热键服务已退出。".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        let cleanup_prompt = !confirming_hotkey && self.startup_cleanup_prompt;
        let update_prompt =
            !confirming_hotkey && !cleanup_prompt && self.startup_update_notice.is_some();
        let modal_open = confirming_hotkey || cleanup_prompt || update_prompt;
        egui::TopBottomPanel::bottom("controls")
            .frame(
                egui::Frame::none()
                    .fill(SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, DIVIDER))
                    .inner_margin(egui::Margin::symmetric(22.0, 13.0)),
            )
            .show(ctx, |ui| {
                if let Some(error) = &self.error {
                    ui.colored_label(Color32::from_rgb(255, 144, 153), error);
                    ui.add_space(6.0);
                }
                ui.horizontal(|ui| {
                    let waiting = self
                        .worker
                        .as_ref()
                        .is_some_and(|w| !w.connected.load(Ordering::Relaxed));
                    let status = if self.running && self.enabled_mask() == 0 {
                        "功能已暂停"
                    } else if self.running && waiting {
                        "等待目标窗口"
                    } else if self.running {
                        "热键运行中"
                    } else if self.worker.is_some() {
                        "正在启动"
                    } else {
                        "热键已停止"
                    };
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                    let color = if self.running && waiting {
                        Color32::from_rgb(255, 174, 66)
                    } else if self.running && self.enabled_mask() != 0 {
                        ACCENT
                    } else {
                        MUTED
                    };
                    ui.painter()
                        .circle_filled(dot.center(), 7., color.gamma_multiply(0.13));
                    ui.painter().circle_filled(dot.center(), 3.6, color);
                    ui.colored_label(if self.running { color } else { TEXT }, status);
                    if !self.target_title.is_empty() && ui.available_width() > 530. {
                        ui.separator();
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width().min(490.) - 305., 34.),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&self.target_title).color(MUTED),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let active = self.worker.is_some();
                        let label = if active {
                            "停止热键"
                        } else {
                            "启动热键"
                        };
                        let action = footer_button(
                            if active { icons::STOP } else { icons::PLAY },
                            label,
                            Some(if active { CORAL } else { ACCENT }),
                        );
                        if ui
                            .add_enabled(!consumed_click && !modal_open, action)
                            .clicked()
                        {
                            if active {
                                self.stop();
                            } else {
                                self.start();
                            }
                        }
                        let launch = footer_button(icons::GAME_CONTROLLER, "启动游戏", None);
                        if ui
                            .add_enabled(!consumed_click && !modal_open, launch)
                            .clicked()
                        {
                            if let Some((directory, _)) = self.effective_game_directory() {
                                self.error = std::process::Command::new(
                                    directory.join(game_install::GAME_EXE),
                                )
                                .current_dir(&directory)
                                .spawn()
                                .err()
                                .map(|error| format!("启动游戏失败：{error}"));
                            } else {
                                self.page = Page::Settings;
                                self.error = Some("请在设置页选择游戏目录。".into());
                            }
                        }
                    });
                });
            });

        egui::SidePanel::left("navigation")
            .exact_width(if ctx.screen_rect().width() < 920. {
                172.
            } else {
                196.
            })
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin {
                        left: 12.0,
                        right: 12.0,
                        top: 10.0,
                        bottom: 20.0,
                    }),
            )
            .show(ctx, |ui| {
                if modal_open || consumed_click {
                    ui.disable();
                }
                if ui.available_height() < 465. {
                    ui.spacing_mut().item_spacing.y = 3.;
                }
                let brand = ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 40.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if let Some(icon) = &self.brand_icon {
                            ui.image((icon.id(), egui::Vec2::splat(32.0)));
                        }
                        ui.label(
                            RichText::new("绿玩变异工具箱")
                                .size(if ui.available_width() < 114. {
                                    14.
                                } else {
                                    16.
                                })
                                .strong(),
                        );
                    },
                );
                handle_window_drag(brand.response.interact(egui::Sense::click_and_drag()));
                ui.add_space(5.0);
                ui.separator();
                ui.add_space(8.0);
                for page in [
                    Page::Home,
                    Page::Pickup,
                    Page::Battle,
                    Page::Flight,
                    Page::MultiInstance,
                ] {
                    navigation_item(ui, &mut self.page, page);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.label(
                        RichText::new(format!("  v{CURRENT_VERSION}   ·   ©Jiaozi"))
                            .size(12.0)
                            .color(MUTED),
                    );
                    if INPUT_TEST {
                        ui.label(RichText::new("  一键丢弃测试版").size(13.0).color(ACCENT));
                    }
                    ui.add_space(4.);
                    ui.separator();
                    ui.add_space(4.);
                    navigation_item(ui, &mut self.page, Page::Settings);
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin {
                        left: 18.0,
                        right: 18.0,
                        top: 10.0,
                        bottom: 16.0,
                    }),
            )
            .show(ctx, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 40.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add_space(4.);
                        let heading =
                            ui.heading(RichText::new(self.page.title()).size(22.0).strong());
                        if !consumed_click {
                            handle_window_drag(heading.interact(egui::Sense::click_and_drag()));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            window_controls(ui, !consumed_click);
                            ui.add_space(2.0);
                            ui.separator();
                            if ui
                                .add_enabled_ui(
                                    self.tray.is_some() && !consumed_click && !modal_open,
                                    |ui| {
                                        title_bar_button(
                                            ui,
                                            icons::TRAY_ARROW_DOWN,
                                            "收起到托盘",
                                            CONTROL,
                                        )
                                    },
                                )
                                .inner
                                && !self.tray.as_ref().is_some_and(tray::Tray::hide)
                            {
                                self.error = Some("暂时无法在系统托盘显示图标。".into());
                            }
                            let (_, drag) = ui.allocate_exact_size(
                                ui.available_size(),
                                egui::Sense::click_and_drag(),
                            );
                            if !consumed_click {
                                handle_window_drag(drag);
                            }
                        });
                    },
                );
                if modal_open {
                    ui.disable();
                }
                ui.add_space(6.0);
                egui::Frame::none()
                    .fill(EDITOR_BACKGROUND)
                    .stroke(Stroke::new(1.0_f32, DIVIDER))
                    .rounding(15.0)
                    .inner_margin(13.0)
                    .show(ui, |ui| {
                        let jump = if self.page == Page::Battle && !consumed_click {
                            quick_links(
                                ui,
                                &[
                                    self.spear_enabled,
                                    self.whip_enabled,
                                    self.whip_switch_enabled,
                                    self.whip_no_slow_enabled,
                                    self.gun_enabled && self.gun_key.code != 0,
                                ],
                            )
                        } else {
                            None
                        };
                        egui::ScrollArea::vertical()
                            .id_salt(self.page.title())
                            .auto_shrink([false; 2])
                            .show(ui, |ui| {
                                ui.add_enabled_ui(!consumed_click, |ui| {
                                    match self.page {
                                        Page::Home => return self.home_page(ui),
                                        Page::Flight => return self.flight_settings(ui),
                                        Page::Settings => return self.settings_page(ui),
                                        Page::MultiInstance => return self.multi_instance_page(ui),
                                        Page::Battle => {
                                            self.battle_settings(ui, jump);
                                            ui.add_space(12.0);
                                            jump_here(ui, jump, 2);
                                            self.whip_switch_settings(ui);
                                            ui.add_space(12.0);
                                            jump_here(ui, jump, 3);
                                            self.whip_no_slow_settings(ui);
                                            ui.add_space(12.0);
                                            jump_here(ui, jump, 4);
                                            self.gun_settings(ui);
                                            return;
                                        }
                                        Page::Pickup => {}
                                    }
                                    card(ui, |ui| {
                                        feature_header(
                                            ui,
                                            icons::HAND_GRABBING,
                                            "快捷拾取",
                                            &mut self.pickup_enabled,
                                        );
                                        if !self.pickup_enabled {
                                            return;
                                        }
                                        feature_hint(ui, "按住拾取热键，连续向下滚动滚轮并按 F。");
                                        ui.add_space(4.0);
                                        ui.add_enabled_ui(self.worker.is_none(), |ui| {
                                            row(ui, "拾取热键", |ui| {
                                                self.hotkey_button(ui, HotkeyField::Pickup)
                                            });
                                            row(ui, "拾取连发间隔", |ui| {
                                                ui.add_sized(
                                                    field_size(),
                                                    egui::DragValue::new(
                                                        &mut self.pickup_interval_ms,
                                                    )
                                                    .suffix(" ms")
                                                    .range(1..=u32::MAX),
                                                );
                                            });
                                        });
                                    });
                                    ui.add_space(12.0);
                                    card(ui, |ui| {
                                        feature_header(
                                            ui,
                                            icons::KEYBOARD,
                                            "长按 F 连点",
                                            &mut self.f_repeat_enabled,
                                        );
                                        if self.f_repeat_enabled {
                                            feature_description(
                                                ui,
                                                "单击 F 照常，按住 250 ms 后开始连点。",
                                            );
                                        }
                                    });
                                    ui.add_space(12.0);
                                    card(ui, |ui| self.discard_options(ui));
                                });
                            });
                    });
            });
        self.show_hotkey_conflict(ctx);
        if cleanup_prompt {
            self.show_startup_cleanup(ctx);
        } else if update_prompt {
            self.show_startup_update(ctx);
        }
        if let Some(worker) = &self.worker {
            worker.enabled.store(self.enabled_mask(), Ordering::Relaxed);
        }
        if let Some(overlay) = &self.overlay {
            let target = (self.running && self.overlay_enabled && !self.target_path.is_empty())
                .then_some(self.target_path.as_str());
            overlay.update(
                target,
                self.worker.as_ref(),
                self.bound_mask(),
                self.overlay_switches,
                self.overlay_opacity,
            );
        }
        self.crosshair.update(ctx, &self.target_path);
    }
}

fn navigation_item(ui: &mut egui::Ui, current: &mut Page, page: Page) {
    let selected = *current == page;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            ui.available_width(),
            if ui.ctx().screen_rect().height() < 570. {
                34.
            } else {
                41.
            },
        ),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            page.title(),
        )
    });
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            8.0,
            if selected {
                Color32::from_rgb(27, 56, 57)
            } else {
                CONTROL
            },
        );
    }
    if selected {
        let indicator = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 4.0, rect.center().y),
            egui::vec2(3.0, 16.0),
        );
        ui.painter().rect_filled(indicator, 2.0, ACCENT);
    }
    let color = if selected {
        ACCENT
    } else if ui.is_enabled() {
        Color32::from_rgb(197, 208, 222)
    } else {
        MUTED
    };
    ui.painter().text(
        rect.left_center() + egui::vec2(24.0, 0.0),
        egui::Align2::CENTER_CENTER,
        page.icon(),
        icon_font(18.0),
        color,
    );
    ui.painter().text(
        rect.left_center() + egui::vec2(46.0, 0.0),
        egui::Align2::LEFT_CENTER,
        page.title(),
        egui::FontId::proportional(15.0),
        color,
    );
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect.shrink(1.0), 8.0, Stroke::new(1.0_f32, ACCENT));
    }
    if response.clicked() {
        *current = page;
    }
}

fn setup_style(ctx: &egui::Context) {
    let mut style = egui::Style {
        visuals: egui::Visuals::dark(),
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(10.0, 6.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::proportional(14.0));
    style.spacing.scroll.bar_width = 5.;
    style.spacing.scroll.floating = true;
    style.spacing.interact_size.y = FIELD_HEIGHT;
    style.spacing.button_padding = egui::vec2(12.0, 5.0);
    let visuals = &mut style.visuals;
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = SURFACE;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.window_rounding = egui::Rounding::same(12.0);
    visuals.menu_rounding = egui::Rounding::same(9.0);
    visuals.extreme_bg_color = INPUT_BACKGROUND;
    visuals.code_bg_color = INPUT_BACKGROUND;
    visuals.faint_bg_color = EDITOR_BACKGROUND;
    visuals.hyperlink_color = ACCENT;
    visuals.text_cursor.stroke = Stroke::new(2.0_f32, ACCENT);
    visuals.slider_trailing_fill = true;
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.weak_bg_fill = SURFACE;
    widgets.noninteractive.bg_fill = SURFACE;
    widgets.noninteractive.bg_stroke.color = DIVIDER;
    widgets.noninteractive.fg_stroke.color = TEXT;
    for (state, fill, border) in [
        (&mut widgets.inactive, CONTROL, BORDER),
        (
            &mut widgets.hovered,
            CONTROL_HOVER,
            Color32::from_rgb(91, 116, 136),
        ),
        (&mut widgets.active, CONTROL_ACTIVE, ACCENT),
        (&mut widgets.open, CONTROL_ACTIVE, ACCENT),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, border);
        state.fg_stroke.color = TEXT;
        state.rounding = egui::Rounding::same(7.0);
        state.expansion = 0.0;
    }
    visuals.selection.bg_fill = CONTROL_ACTIVE;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);

    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let fonts_dir = std::path::PathBuf::from(windir).join("Fonts");
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "toolbox-icons".into(),
        egui_phosphor::Variant::Regular.font_data(),
    );
    fonts
        .families
        .insert(icon_font(17.0).family, vec!["toolbox-icons".into()]);
    let header_icon_face = "feature-header-icons";
    fonts.font_data.insert(
        header_icon_face.into(),
        egui_phosphor::Variant::Regular
            .font_data()
            .tweak(egui::epaint::text::FontTweak {
                y_offset: -3.0,
                ..Default::default()
            }),
    );
    fonts.families.insert(
        egui::FontFamily::Name(header_icon_face.into()),
        vec![header_icon_face.into()],
    );
    for (name, filename) in [("cjk", "msyh.ttc"), ("segoe", "segoeui.ttf")] {
        if let Ok(bytes) = std::fs::read(fonts_dir.join(filename)) {
            fonts
                .font_data
                .insert(name.into(), egui::FontData::from_owned(bytes));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
}

fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, DIVIDER))
        .rounding(12.0)
        .inner_margin(egui::Margin::symmetric(18., 15.))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn icon_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("toolbox-icons".into()))
}

fn footer_button(
    icon: &'static str,
    label: &'static str,
    fill: Option<Color32>,
) -> impl egui::Widget {
    move |ui: &mut egui::Ui| {
        let mut button = egui::Button::new("").min_size(egui::vec2(138., 42.));
        let color = if let Some(fill) = fill {
            button = button.fill(fill).stroke(Stroke::NONE);
            ACCENT_TEXT
        } else {
            TEXT
        };
        let response = ui.add(button);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
        });
        let center = response.rect.center();
        let text =
            ui.painter()
                .layout_no_wrap(label.into(), egui::FontId::proportional(15.), color);
        let x = center.x - (text.size().x + 26.) / 2.;
        ui.painter().text(
            egui::pos2(x + 9., center.y - 1.),
            egui::Align2::CENTER_CENTER,
            icon,
            icon_font(18.),
            color,
        );
        // The CJK glyphs sit below their line box's midpoint.
        ui.painter().galley(
            egui::pos2(x + 26., center.y - text.size().y / 2. - 2.),
            text,
            color,
        );
        response
    }
}

fn icon_text(icon: &str, label: &str, color: Color32) -> egui::text::LayoutJob {
    let mut text = egui::text::LayoutJob::default();
    let font = egui::FontId::new(17., egui::FontFamily::Name("feature-header-icons".into()));
    text.append(icon, 0., egui::TextFormat::simple(font, color));
    text.append(
        label,
        8.,
        egui::TextFormat::simple(egui::FontId::proportional(14.), color),
    );
    text
}

fn section_label(icon: &str, label: &str) -> egui::text::LayoutJob {
    let mut text = egui::text::LayoutJob::default();
    let font = egui::FontId::new(19., egui::FontFamily::Name("feature-header-icons".into()));
    text.append(icon, 0., egui::TextFormat::simple(font, ACCENT));
    text.append(
        label,
        10.,
        egui::TextFormat::simple(egui::FontId::proportional(17.), TEXT),
    );
    text
}

fn section_title(ui: &mut egui::Ui, icon: &str, label: &str) {
    ui.label(section_label(icon, label));
    ui.add_space(4.);
}

fn overlay_item_editor(ui: &mut egui::Ui, layout: &mut overlay::Layout) {
    const ROW: f32 = 34.;
    const COUNT: usize = overlay::FEATURES.len();
    let (list, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), ROW * COUNT as f32),
        egui::Sense::hover(),
    );
    let mut movement = None;
    for (index, (name, bit)) in layout.order.rows(overlay::ALL_ITEMS).enumerate() {
        let y = list.top() + ROW * (index as f32 + 0.5);
        let at = |x, w| egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(w, ROW - 2.));
        let row = at(list.center().x, list.width());
        let handle = at(list.left() + 17., 34.);
        // The drag follows the feature, even when it moves to a different row.
        let drag = ui
            .interact(
                handle,
                ui.id().with(("overlay-sort", bit)),
                egui::Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::Grab);
        let active = drag.dragged();
        if active || ui.rect_contains_pointer(row) {
            ui.painter()
                .rect_filled(row, 6., if active { CONTROL_ACTIVE } else { CONTROL });
        }
        ui.painter().text(
            handle.center(),
            egui::Align2::CENTER_CENTER,
            icons::DOTS_SIX_VERTICAL,
            icon_font(18.),
            if active || drag.hovered() {
                ACCENT
            } else {
                MUTED
            },
        );
        if active || drag.drag_stopped() {
            if active {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            if let Some(pointer) = ui.input(|i| i.pointer.interact_pos()) {
                let to = (((pointer.y - list.top()) / ROW).floor() as usize).min(COUNT - 1);
                if to != index {
                    movement = Some((index, to));
                }
                if active && !ui.clip_rect().contains(pointer) {
                    ui.scroll_to_rect(row.translate(egui::vec2(0., pointer.y - y)), None);
                }
            }
        }
        let mut checked = layout.items & bit != 0;
        let label = RichText::new(name).color(if checked { TEXT } else { MUTED });
        let check = at(list.left() + 116., 154.).translate(egui::vec2(0., -2.));
        if ui
            .scope_builder(
                egui::UiBuilder::new()
                    .max_rect(check)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| ui.checkbox(&mut checked, label).changed(),
            )
            .inner
        {
            layout.items ^= bit;
        }
        for (x, icon, tip, to) in [
            (
                list.right() - 52.,
                icons::ARROW_UP,
                "上移",
                index.saturating_sub(1),
            ),
            (
                list.right() - 18.,
                icons::ARROW_DOWN,
                "下移",
                (index + 1).min(COUNT - 1),
            ),
        ] {
            let area = at(x, 32.);
            let response = ui.interact(area, ui.id().with((bit, tip)), egui::Sense::click());
            let color = if to == index {
                BORDER
            } else if response.hovered() {
                ACCENT
            } else {
                MUTED
            };
            ui.painter().text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                icon,
                icon_font(16.),
                color,
            );
            if to != index
                && response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tip)
                    .clicked()
            {
                movement = Some((index, to));
            }
        }
    }
    if let Some((from, to)) = movement {
        layout.order.move_to(from, to);
        ui.ctx().request_repaint();
    }
}

fn option_switch(ui: &mut egui::Ui, label: &str, enabled: &mut bool) {
    row_with_width(ui, label, 46., |ui| {
        let (_, response) =
            ui.allocate_exact_size(egui::vec2(46., FIELD_HEIGHT), egui::Sense::click());
        toggle(ui, response, label, enabled);
    });
}

fn icon_tile(ui: &egui::Ui, center: egui::Pos2, icon: &str, color: Color32, size: f32) {
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(size));
    ui.painter()
        .rect_filled(rect, size * 0.27, color.gamma_multiply(0.12));
    ui.painter().text(
        center,
        egui::Align2::CENTER_CENTER,
        icon,
        icon_font(size * 0.58),
        color,
    );
}

fn feature_header(ui: &mut egui::Ui, icon: &str, label: &str, enabled: &mut bool) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.), egui::Sense::hover());
    let color = match icon {
        icons::CROSSHAIR
        | icons::STACK
        | icons::SPEEDOMETER
        | icons::ARROW_U_UP_LEFT
        | icons::REPEAT => CORAL,
        icons::ROCKET_LAUNCH | icons::ARROWS_CLOCKWISE | icons::ARROWS_LEFT_RIGHT => LILAC,
        icons::KEYBOARD | icons::HAND_GRABBING => BLUE,
        _ => ACCENT,
    };
    icon_tile(
        ui,
        rect.left_center() + egui::vec2(17., 0.),
        icon,
        if *enabled { color } else { MUTED },
        34.,
    );
    ui.painter().text(
        rect.left_center() + egui::vec2(46., 0.),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(17.),
        if *enabled {
            TEXT
        } else {
            Color32::from_rgb(191, 202, 216)
        },
    );
    let area = egui::Rect::from_center_size(
        rect.right_center() - egui::vec2(23., 0.),
        egui::vec2(46., 34.),
    );
    let response = ui.interact(area, ui.id().with(("toggle", label)), egui::Sense::click());
    toggle(ui, response, label, enabled);
}

fn toggle(ui: &egui::Ui, mut response: egui::Response, label: &str, enabled: &mut bool) {
    if response.clicked() {
        *enabled = !*enabled;
        response.mark_changed();
        if !*enabled {
            ui.memory_mut(|memory| memory.close_popup());
        }
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *enabled, label)
    });
    let response = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if *enabled {
            "关闭此功能"
        } else {
            "开启此功能"
        });
    let track = egui::Rect::from_center_size(response.rect.center(), egui::vec2(46., 24.));
    let position = ui.ctx().animate_bool(response.id, *enabled);
    let knob = egui::pos2(
        egui::lerp(track.left() + 12.0..=track.right() - 12.0, position),
        track.center().y,
    );
    let fill = match (*enabled, response.hovered()) {
        (true, true) => Color32::from_rgb(131, 239, 212),
        (true, false) => ACCENT,
        (false, true) => Color32::from_rgb(90, 105, 126),
        (false, false) => Color32::from_rgb(65, 77, 95),
    };
    ui.painter().rect_filled(track, 12., fill);
    ui.painter()
        .circle_filled(knob, 8.5, if *enabled { ACCENT_TEXT } else { TEXT });
    if response.has_focus() {
        ui.painter()
            .rect_stroke(track.expand(2.), 14., Stroke::new(1.0_f32, ACCENT));
    }
}

fn feature_hint(ui: &mut egui::Ui, text: &str) {
    feature_description(ui, text);
    ui.separator();
}

fn feature_description(ui: &mut egui::Ui, text: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 18.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add_space(46.);
            ui.add(egui::Label::new(RichText::new(text).color(MUTED).size(13.)).wrap());
        },
    );
}

fn quick_links(ui: &mut egui::Ui, enabled: &[bool; 5]) -> Option<usize> {
    let names = ["长枪瞬切", "双鞭", "鞭子瞬切", "卡鞭子无减速", "循环切枪"];
    let mut goto = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.;
        let narrow = ui.available_width() < 630.;
        let step = (ui.available_width() - 24.) / 5.;
        for (idx, label) in names.iter().enumerate() {
            let w = if narrow {
                step + [0., -23., 0., 23., 0.][idx]
            } else {
                step
            };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(w, 32.), egui::Sense::click());
            let hover = response.hovered() || response.has_focus();
            ui.painter()
                .rect_filled(rect, 7., if hover { CONTROL_HOVER } else { SURFACE });
            let font = egui::FontId::proportional(if narrow { 13. } else { 14. });
            let title = ui.painter().layout_no_wrap(
                label.to_string(),
                font,
                if hover {
                    TEXT
                } else {
                    Color32::from_rgb(202, 212, 225)
                },
            );
            let x = rect.center().x - title.size().x / 2. + 6.;
            ui.painter().circle_filled(
                egui::pos2(x - 11., rect.center().y),
                3.,
                if enabled[idx] {
                    ACCENT
                } else {
                    Color32::from_rgb(93, 106, 125)
                },
            );
            ui.painter().galley(
                egui::pos2(x, rect.center().y - title.size().y / 2.),
                title,
                TEXT,
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), *label)
            });
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("跳转到{label}"))
                .clicked()
            {
                goto = Some(idx);
            }
        }
    });
    ui.add_space(5.);
    goto
}

fn jump_here(ui: &egui::Ui, jump: Option<usize>, index: usize) {
    if jump == Some(index) {
        ui.scroll_to_rect(
            egui::Rect::from_min_size(ui.next_widget_position(), egui::Vec2::ZERO),
            Some(egui::Align::TOP),
        );
    }
}
fn row(ui: &mut egui::Ui, label: impl Into<egui::WidgetText>, field: impl FnOnce(&mut egui::Ui)) {
    row_with_width(ui, label, FIELD_WIDTH, field);
}

fn row_with_width(
    ui: &mut egui::Ui,
    label: impl Into<egui::WidgetText>,
    width: f32,
    field: impl FnOnce(&mut egui::Ui),
) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), FIELD_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let label_width = (ui.available_width() - width - ui.spacing().item_spacing.x).max(0.0);
            ui.allocate_ui_with_layout(
                egui::vec2(label_width, FIELD_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add(egui::Label::new(label).truncate());
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(width, FIELD_HEIGHT),
                    egui::Layout::top_down(egui::Align::Center),
                    field,
                );
            });
        },
    );
}

fn field_size() -> [f32; 2] {
    [FIELD_WIDTH, FIELD_HEIGHT]
}

fn slot_field(ui: &mut egui::Ui, id: &str, value: &mut u8) {
    slot_dropdown(ui, id, value, FIELD_WIDTH);
}

fn slot_dropdown(ui: &mut egui::Ui, id: &str, value: &mut u8, width: f32) {
    dropdown(ui, id, &value.to_string(), width, |ui| {
        for number in SLOTS {
            let button = egui::Button::new(number.to_string()).selected(number == *value);
            if ui
                .add_sized([ui.available_width(), FIELD_HEIGHT], button)
                .clicked()
            {
                *value = number;
                ui.memory_mut(|mem| mem.close_popup());
            }
        }
    });
}

fn dropdown(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    width: f32,
    options: impl FnOnce(&mut egui::Ui),
) {
    let popup_id = ui.make_persistent_id(id);
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding.x = (width * 0.25).min(24.0);
            ui.add_sized([width, FIELD_HEIGHT], egui::Button::new(label).truncate())
        })
        .inner
        .on_hover_text(label);
    if response.clicked() {
        ui.memory_mut(|mem| mem.toggle_popup(popup_id));
    }
    let arrow = egui::pos2(response.rect.right() - 14.0, response.rect.center().y);
    ui.painter().add(egui::Shape::line(
        vec![
            arrow + egui::vec2(-3.5, -2.0),
            arrow + egui::vec2(0.0, 2.0),
            arrow + egui::vec2(3.5, -2.0),
        ],
        Stroke::new(1.2_f32, MUTED),
    ));
    let placement = if ui.ctx().screen_rect().bottom() - response.rect.bottom() < 320.
        && response.rect.center().y > ui.ctx().screen_rect().center().y
    {
        egui::AboveOrBelow::Above
    } else {
        egui::AboveOrBelow::Below
    };
    egui::popup::popup_above_or_below_widget(
        ui,
        popup_id,
        &response,
        placement,
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        options,
    );
}

fn recover_startup_window(mut viewport: egui::ViewportBuilder) -> egui::ViewportBuilder {
    let [min_width, min_height] = MIN_WINDOW_SIZE;
    if viewport.inner_size.is_some_and(|size| {
        // Windows converts saved physical pixels back to logical points at the current DPI.
        let (width, height) = (size.x.round(), size.y.round());
        !width.is_finite()
            || !height.is_finite()
            || width < min_width
            || height < min_height
            || (width == 850. && height == 690.)
            || (width == min_width && height == min_height)
    }) {
        viewport.inner_size = Some(DEFAULT_WINDOW_SIZE.into());
        viewport.position = None;
    }
    viewport
}

fn main() -> eframe::Result<()> {
    if unsafe { IsUserAnAdmin() } == 0 {
        startup_message("请通过 Windows 用户账户控制提示，以管理员身份运行工具箱。");
        return Ok(());
    }
    if let Err(error) = instance::wait_for_update_exit() {
        startup_message(&format!(
            "自动重启失败（{error}）。请完全退出旧版后，从原入口打开新版。"
        ));
        return Ok(());
    }
    let _instance = match instance::Instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None)
            if std::env::args_os()
                .nth(1)
                .is_some_and(|arg| arg == startup::ARG) =>
        {
            return Ok(());
        }
        Ok(None) => {
            startup_message(
                "已有工具箱在运行。请关闭原窗口，或在托盘图标上右键选择「退出」，再打开本版。",
            );
            return Ok(());
        }
        Err(error) => {
            startup_message(&format!("无法检查工具箱是否已在运行：{error}"));
            return Ok(());
        }
    };
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/toolbox.png"))
        .expect("embedded application icon must be a valid PNG");
    if !INPUT_TEST {
        updates::cleanup_replacement_backup();
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("LvwanMutationToolbox")
            .with_decorations(false)
            .with_icon(icon.clone())
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE),
        window_builder: Some(Box::new(recover_startup_window)),
        ..Default::default()
    };
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(|cc| {
            let mut app = App::new(&cc.egui_ctx);
            app.brand_icon = Some(cc.egui_ctx.load_texture(
                "toolbox-brand",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            ));
            if let Some(storage) = cc.storage {
                app.restore(storage);
            }
            app.detected_game_install = game_install::detect_offline();
            match game_install::observe_running_directory(
                Arc::clone(&app.remembered_game_directory),
                cc.egui_ctx.clone(),
            ) {
                Ok(observer) => app.game_directory_observer = Some(observer),
                Err(error) => {
                    app.game_directory_error = Some(format!("无法自动监测游戏进程：{error}"));
                }
            }
            if !INPUT_TEST {
                if let Err(error) = shortcuts::create_desktop_shortcut() {
                    app.error = Some(format!("桌面快捷方式创建失败：{error}"));
                }
            }
            if let Ok(handle) = cc.window_handle() {
                if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                    match tray::Tray::install(
                        handle.hwnd.get() as _,
                        Arc::clone(&app.power_epoch),
                        cc.egui_ctx.clone(),
                    ) {
                        Ok(tray) => app.tray = Some(tray),
                        Err(error) => app.error = Some(format!("托盘初始化失败：{error}")),
                    }
                }
            }
            match overlay::Overlay::create(app.overlay_opacity, app.overlay_layout.clone()) {
                Ok(overlay) => app.overlay = Some(overlay),
                Err(error) => {
                    app.error
                        .get_or_insert_with(|| format!("功能悬浮窗初始化失败：{error}"));
                }
            }
            match crosshair::Window::create() {
                Ok(window) => app.crosshair.window = Some(window),
                Err(error) => {
                    app.error
                        .get_or_insert_with(|| format!("屏幕准心初始化失败：{error}"));
                }
            }
            if app.auto_start_hotkeys {
                app.start();
            }
            if !INPUT_TEST {
                if !app.ignore_startup_cleanup {
                    app.scan_old_versions(true);
                }
                app.check_startup_update();
            }
            Ok(Box::new(app))
        }),
    )
}

fn startup_message(message: &str) {
    let title: Vec<u16> = WINDOW_TITLE.encode_utf16().chain([0]).collect();
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_replaces_collapsed_window_geometry() {
        use super::*;

        let origin = Some(egui::Pos2::ZERO);
        for size in [[64.0, 64.0], MIN_WINDOW_SIZE, [650.4, 489.7], [850.0, 64.0]] {
            let recovered = recover_startup_window(
                egui::ViewportBuilder::default()
                    .with_position([0.0, 0.0])
                    .with_inner_size(size),
            );
            assert_eq!(recovered.inner_size, Some(DEFAULT_WINDOW_SIZE.into()));
            assert_eq!(recovered.position, None);
        }

        let normal = recover_startup_window(
            egui::ViewportBuilder::default()
                .with_position([0.0, 0.0])
                .with_inner_size([900.0, 640.0]),
        );
        assert_eq!(normal.inner_size, Some(egui::vec2(900.0, 640.0)));
        assert_eq!(normal.position, origin);
    }

    use super::*;

    #[test]
    fn compact_dashboard_links_reach_battle_and_its_last_section() {
        use egui::{Event, PointerButton, Pos2, Rect};
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_WINDOW_SIZE.into());
        let frame = |app: &mut App, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.draw(ctx),
            )
        };
        let find = |out: &egui::FullOutput, label: &str, sidebar: bool| {
            out.shapes
                .iter()
                .find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape {
                        let c = t.pos + t.galley.size() / 2.;
                        if t.galley.text() == label
                            && (c.x < 150.) == sidebar
                            && s.clip_rect.contains(c)
                            && screen.contains(c)
                        {
                            return Some(c);
                        }
                    }
                    None
                })
                .unwrap_or_else(|| panic!("missing visible label {label}"))
        };
        let click = |pos, pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ]
        };
        frame(&mut app, vec![]);
        let out = frame(&mut app, vec![]);
        find(&out, "设置", true);
        find(&out, "管理实例", false);
        let battle = find(&out, "战斗", false);
        frame(&mut app, click(battle, true));
        frame(&mut app, click(battle, false));
        assert!(app.page == Page::Battle);
        let out = frame(&mut app, vec![]);
        let link = find(&out, "循环切枪", false);
        frame(&mut app, click(link, true));
        frame(&mut app, click(link, false));
        for _ in 0..40 {
            frame(&mut app, vec![]);
        }
        let out = frame(&mut app, vec![]);
        assert!(find(&out, "循环切枪", false).y < 120.);
        assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()=="循环切枪" && t.pos.y>120. && s.clip_rect.contains(t.pos))));
    }

    #[derive(Default)]
    struct TestStorage(std::collections::HashMap<String, String>);

    impl eframe::Storage for TestStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn controls_keep_the_toolbox_palette_when_the_system_theme_changes() {
        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                system_theme: Some(egui::Theme::Light),
                ..Default::default()
            },
            |_| {},
        );
        setup_style(&ctx);

        for theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let _ = ctx.run(
                egui::RawInput {
                    system_theme: Some(theme),
                    ..Default::default()
                },
                |ctx| {
                    assert_eq!(ctx.theme(), egui::Theme::Dark);
                    let style = ctx.style();
                    assert_eq!(style.visuals.extreme_bg_color, INPUT_BACKGROUND);
                    assert_eq!(style.visuals.widgets.inactive.weak_bg_fill, CONTROL);
                    assert_eq!(style.visuals.widgets.open.fg_stroke.color, TEXT);
                },
            );
        }
    }

    #[test]
    fn turning_off_a_feature_hides_and_preserves_its_details() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.whip_switch_charge_ms = 275;
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(550.0, 500.0),
                )),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.whip_switch_settings(ui));
            })
        };
        let expanded = render(Vec::new());
        let shows_charge = |output: &egui::FullOutput| {
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "蓄力时间")
            })
        };
        assert!(shows_charge(&expanded));
        let position = expanded
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(track) if track.fill == ACCENT => Some(track.rect.center()),
                _ => None,
            })
            .expect("expanded switch track");
        let pointer = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        render(vec![egui::Event::PointerMoved(position), pointer(true)]);
        let collapsed = render(vec![pointer(false)]);
        assert!(!shows_charge(&collapsed));
        render(vec![pointer(true)]);
        let reopened = render(vec![pointer(false)]);
        assert!(shows_charge(&reopened));
        assert!(app.whip_switch_enabled);
        assert_eq!(app.whip_switch_charge_ms, 275);
    }

    #[test]
    fn drag_and_arrow_reorder_without_changing_visible_items() {
        let ctx = egui::Context::default();
        setup_style(&ctx);
        let mut layout = overlay::Layout {
            items: PICKUP_ENABLED | SIDE_ENABLED,
            ..Default::default()
        };
        let mut render = |events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(500., 450.),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::none())
                    .show(ctx, |ui| overlay_item_editor(ui, &mut layout));
            });
            layout
        };
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let start = egui::pos2(17., 17.);
        let end = egui::pos2(17., 17. + 34. * 3.);
        render(vec![]);
        render(vec![egui::Event::PointerMoved(start), press(start, true)]);
        render(vec![egui::Event::PointerMoved(end)]);
        let moved = render(vec![press(end, false)]);
        assert_eq!(Vec::from(moved.order)[3], PICKUP_ENABLED);
        let arrow = egui::pos2(448., end.y);
        render(vec![egui::Event::PointerMoved(arrow), press(arrow, true)]);
        let adjusted = render(vec![press(arrow, false)]);
        assert_eq!(Vec::from(adjusted.order)[2], PICKUP_ENABLED);
        assert_eq!(adjusted.items, PICKUP_ENABLED | SIDE_ENABLED);
    }

    #[test]
    fn overlay_changes_round_trip_without_changing_bindings() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.pickup = Binding::new(0x77, "F8");
        let all = overlay::ALL_ITEMS;
        assert_eq!(app.bound_mask(), all & !GUN_ENABLED);
        app.gun_key = Binding::mouse(egui::PointerButton::Extra1);
        assert_eq!(app.bound_mask(), all);
        let start = app.enabled_mask();
        for i in 0..windows::HOTKEY_COUNT {
            let bit = 1 << i;
            app.toggle_features(bit);
            assert_eq!(app.enabled_mask(), start ^ ((bit << 1) - 1));
        }
        app.overlay_switches = false;
        app.overlay_layout.set(overlay::Layout {
            items: WHIP_ENABLED | QUICK_ENABLED,
            order: overlay::Order::from(vec![QUICK_ENABLED, WHIP_ENABLED]),
            ..Default::default()
        });
        let mut storage = TestStorage::default();
        eframe::App::save(&mut app, &mut storage);
        let mut reopened = App::new(&ctx);
        reopened.restore(&storage);
        assert_eq!(reopened.enabled_mask(), start ^ all);
        assert!(!reopened.overlay_switches);
        assert_eq!(reopened.overlay_layout.get(), app.overlay_layout.get());
        assert_eq!(
            reopened.trigger_bindings().map(|(_, k)| k.code),
            app.trigger_bindings().map(|(_, k)| k.code)
        );
        let mut legacy = serde_json::to_value(app.saved_settings()).unwrap();
        legacy.as_object_mut().unwrap().remove("overlay_switches");
        legacy.as_object_mut().unwrap().remove("overlay_layout");
        assert_eq!(
            serde_json::from_value::<SavedSettings>(legacy.clone())
                .unwrap()
                .overlay_layout,
            overlay::Layout::default()
        );
        assert!(
            serde_json::from_value::<SavedSettings>(legacy)
                .unwrap()
                .overlay_switches
        );
    }

    #[test]
    fn discard_conflicts_are_confirmed_and_saved_without_reassigning_pickup() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        assert_eq!(app.bound_mask() & DISCARD_ENABLED, 0);
        app.set_discard(true);
        assert!(app.hotkey_conflict.is_some());
        app.resolve_hotkey_conflict(false);
        assert!(!app.discard.enabled);
        assert_eq!(app.pickup.code, discard::VK_G);
        app.set_discard(true);
        app.resolve_hotkey_conflict(true);
        assert!(app.discard.enabled);
        assert_eq!(app.pickup.code, 0);
        app.discard.hold_ms = 650;
        app.discard.interval_ms = 55;
        let mut storage = TestStorage::default();
        eframe::App::save(&mut app, &mut storage);
        let mut reopened = App::new(&ctx);
        reopened.restore(&storage);
        assert_eq!(reopened.pickup.code, 0);
        assert!(reopened.discard.enabled);
        assert_eq!(reopened.settings().unwrap().discard.hold_ms, 650);
        assert_eq!(reopened.settings().unwrap().discard.interval_ms, 55);
        reopened.listening = Some(HotkeyField::Pickup);
        press(&ctx, &mut reopened, egui::Key::G);
        assert!(reopened.hotkey_conflict.is_some());
        reopened.resolve_hotkey_conflict(true);
        assert!(!reopened.discard.enabled);
        assert_eq!(reopened.pickup.code, discard::VK_G);
    }

    #[test]
    fn gun_trigger_excludes_left_and_respects_conflict_confirmation() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.gun_enabled = true;
        app.listening = Some(HotkeyField::Gun);
        click(&ctx, &mut app, egui::PointerButton::Primary);
        assert!(app.listening.is_some());
        assert_eq!(app.enabled_mask() & GUN_ENABLED, 0);
        press(&ctx, &mut app, egui::Key::G);
        assert!(app.hotkey_conflict.is_some());
        app.resolve_hotkey_conflict(true);
        assert_eq!(app.pickup.code, 0);
        assert_eq!(app.settings().unwrap().gun_key, b'G' as u32);
        assert_ne!(app.enabled_mask() & GUN_ENABLED, 0);
        app.listening = Some(HotkeyField::Pickup);
        press(&ctx, &mut app, egui::Key::G);
        assert!(app.hotkey_conflict.is_some());
        app.resolve_hotkey_conflict(true);
        assert_eq!(app.gun_key.code, 0);
        assert_eq!(app.enabled_mask() & GUN_ENABLED, 0);
    }

    #[test]
    fn old_or_invalid_gun_settings_never_register_a_left_click() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let mut legacy = serde_json::to_value(app.saved_settings()).unwrap();
        legacy.as_object_mut().unwrap().remove("gun_cycle");
        let saved = serde_json::from_value(legacy).unwrap();
        app.apply_settings(saved);
        assert!(!app.gun_enabled);
        assert_eq!(app.gun_slots, [1, 2]);
        let mut saved = app.saved_settings();
        let guns = saved.gun_cycle.as_mut().unwrap();
        guns.key = 1;
        guns.enabled = true;
        guns.slots = vec![5, 5];
        app.apply_settings(saved);
        assert_eq!(app.gun_key.code, 0);
        assert_eq!(app.gun_slots, [1, 2]);
        assert!(!app.gun_enabled);
    }

    #[test]
    fn importing_parameters_preserves_loadout_and_local_settings() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let mut preset = app.saved_settings();
        preset.weapon = 3;
        preset.swap = 4;
        preset.whip.slots = [3, 4];
        preset.whip_switch.slots = [4, 5];
        preset.whip_no_slow.slot = 7;
        preset.gun_cycle = Some(SavedGuns {
            key: 5,
            enabled: true,
            slots: vec![7, 3, 4],
            delay_ms: 235,
            cooldown_ms: 280,
            auto_attack: true,
        });
        preset.flight.jet_slot = 2;
        preset.pickup = 5;
        preset.pickup_enabled = false;
        preset.target_path = "other.exe".into();
        preset.custom_game_directory = Some(PathBuf::from("other"));
        preset.pickup_interval_ms = 14;
        preset.discard = Some(discard::Config {
            enabled: true,
            hold_ms: 800,
            interval_ms: 60,
        });
        preset.whip_switch_return_ms = 67;
        preset.flight.side_random_max_ms = 25;
        preset.spin.pixels = 18;
        let mut expected = app.saved_settings();
        expected.gun_cycle.as_mut().unwrap().delay_ms = 235;
        expected.gun_cycle.as_mut().unwrap().cooldown_ms = 280;
        expected.pickup_interval_ms = 14;
        expected.discard.as_mut().unwrap().hold_ms = 800;
        expected.discard.as_mut().unwrap().interval_ms = 60;
        expected.whip_switch_return_ms = 67;
        expected.flight.side_random_max_ms = 25;
        expected.spin.pixels = 18;
        app.apply_feature_parameters(&preset);
        assert_eq!(
            serde_json::to_value(app.saved_settings()).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    #[test]
    fn saves_and_restores_macro_configuration() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.ignore_startup_cleanup = true;
        app.gun_key = Binding::mouse(egui::PointerButton::Extra1);
        app.gun_enabled = true;
        app.gun_slots = vec![7, 3, 2];
        app.gun_delay_ms = 321;
        app.gun_cooldown_ms = 456;
        app.gun_auto_attack = true;
        app.pickup = Binding::mouse(egui::PointerButton::Extra2);
        app.spear = Binding::from_code(0x77).unwrap();
        app.attack = Binding::mouse(egui::PointerButton::Secondary);
        app.weapon = 7;
        app.swap = 4;
        app.pickup_interval_ms = 13;
        app.delays = [2, 300, 2, 4, 8];
        app.pickup_enabled = false;
        app.quick = Binding::from_code(0x79).unwrap();
        app.quick_enabled = false;
        app.jet_slot = 5;
        app.jet_delay_ms = 75;
        app.jet_equip_delay_ms = 165;
        app.side_ms = 845;
        app.side_segments = vec![
            flight::SideSegment {
                after_ms: 1000,
                duration_ms: 210,
            },
            flight::SideSegment {
                after_ms: 2000,
                duration_ms: 320,
            },
        ];
        app.side_random_max_ms = 35;
        app.side_toggle_mode = true;
        app.quick_auto_side = true;
        app.spin = Binding::from_code(0x73).unwrap();
        app.spin_enabled = false;
        app.spin_pixels = 23;
        app.target_path = "C:\\Games\\preternatural.exe".into();
        app.target_title = "超自然行动组".into();
        app.custom_game_directory = Some(PathBuf::from(r"C:\Games\Alternative"));
        *app.remembered_game_directory.lock().unwrap() = Some(PathBuf::from(r"C:\Games"));
        app.overlay_enabled = false;
        app.overlay_opacity = 67;
        app.crosshair.settings = crosshair::Settings {
            enabled: true,
            style: crosshair::Style::Dot,
            opacity: 73,
            color: [240, 80, 90],
            size: 31,
            image_scale: 137,
            image_path: None,
        };
        app.whip_enabled = false;
        app.whip = Binding::from_code(0x7a).unwrap();
        app.whip_slots = [7, 3];
        app.whip_charge_ms = 600;
        app.whip_wait_ms = 140;
        app.whip_switch_enabled = false;
        app.whip_switch = Binding::from_code(0x7b).unwrap();
        app.whip_switch_slots = [4, 6];
        app.whip_switch_charge_ms = 340;
        app.whip_switch_recovery_ms = 280;

        let mut storage = TestStorage::default();
        eframe::App::save(&mut app, &mut storage);
        let mut reopened = App::new(&ctx);
        reopened.restore(&storage);
        assert!(reopened.ignore_startup_cleanup);
        assert_eq!(reopened.settings().unwrap().gun_slots, [7, 3, 2]);
        assert_eq!(reopened.settings().unwrap().gun_delay_ms, 321);
        assert_eq!(reopened.settings().unwrap().gun_cooldown_ms, 456);
        assert!(reopened.settings().unwrap().gun_auto_attack);
        assert_eq!(reopened.settings().unwrap().gun_key, 5);
        assert_eq!(reopened.pickup.label, "鼠标侧键 2");
        assert_eq!(reopened.spear.label, "F8");
        assert_eq!(reopened.attack.label, "鼠标右键");
        assert_eq!((reopened.weapon, reopened.swap), (7, 4));
        assert_eq!(reopened.pickup_interval_ms, 13);
        assert_eq!(reopened.delays, [2, 300, 20, 4, 20]);
        assert_eq!(
            reopened.enabled_mask(),
            SPEAR_ENABLED | SIDE_ENABLED | F_REPEAT_ENABLED | GUN_ENABLED
        );
        assert_eq!(reopened.quick.label, "F10");
        assert_eq!(reopened.jet_slot, 5);
        assert_eq!(reopened.jet_delay_ms, 75);
        assert_eq!(reopened.settings().unwrap().jet_equip_delay_ms, 165);
        assert_eq!(reopened.side_ms, 845);
        assert_eq!(reopened.side_segments, app.side_segments);
        assert_eq!(reopened.side_random_max_ms, 35);
        assert!(reopened.side_toggle_mode);
        assert!(reopened.quick_auto_side);
        assert_eq!(reopened.spin.label, "F4");
        assert!(!reopened.spin_enabled);
        assert_eq!(reopened.spin_pixels, 23);
        assert_eq!(reopened.settings().unwrap().target_path, app.target_path);
        assert_eq!(reopened.target_title, "超自然行动组");
        assert_eq!(reopened.custom_game_directory, app.custom_game_directory);
        assert_eq!(
            reopened
                .remembered_game_directory
                .lock()
                .unwrap()
                .as_deref(),
            Some(std::path::Path::new(r"C:\Games"))
        );
        assert!(!reopened.overlay_enabled);
        assert_eq!(reopened.overlay_opacity, 67);
        assert_eq!(reopened.crosshair.settings, app.crosshair.settings);
        assert_eq!(reopened.whip.label, "F11");
        assert_eq!(reopened.whip_slots, [7, 3]);
        assert_eq!(reopened.whip_charge_ms, 600);
        assert_eq!(reopened.whip_wait_ms, 140);
        assert_eq!(reopened.whip_switch.label, "F12");
        assert_eq!(reopened.whip_switch_slots, [4, 6]);
        assert_eq!(reopened.whip_switch_charge_ms, 340);
        assert_eq!(reopened.whip_switch_recovery_ms, 280);
        assert_eq!((reopened.weapon, reopened.swap), (7, 4));
        assert!(reopened.worker.is_none());
    }

    fn input(ctx: &egui::Context, app: &mut App, event: egui::Event) {
        let input = egui::RawInput {
            events: vec![event],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.capture_hotkey(ctx);
        });
    }

    fn press(ctx: &egui::Context, app: &mut App, key: egui::Key) {
        for pressed in [true, false] {
            input(
                ctx,
                app,
                egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            );
        }
    }

    fn click(ctx: &egui::Context, app: &mut App, button: egui::PointerButton) {
        input(
            ctx,
            app,
            egui::Event::PointerButton {
                pos: egui::pos2(70.0, 70.0),
                button,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        );
    }

    #[test]
    fn hotkey_capture_accepts_keys_and_keeps_previous_binding_on_cancel() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.listening = Some(HotkeyField::Pickup);
        press(&ctx, &mut app, egui::Key::H);
        assert!(app.hotkey_conflict.is_some());
        app.resolve_hotkey_conflict(false);
        assert_eq!(app.pickup.label, "G");
        assert_eq!(app.spear.label, "H");
        app.listening = Some(HotkeyField::Pickup);
        press(&ctx, &mut app, egui::Key::F8);
        assert_eq!(app.pickup.label, "F8");
        assert!(app.listening.is_none());
        app.listening = Some(HotkeyField::Spear);
        press(&ctx, &mut app, egui::Key::Escape);
        assert_eq!(app.spear.label, "H");
        assert!(app.listening.is_none());
        assert_eq!(app.settings().unwrap().pickup_interval_ms, 2);
        app.pickup_interval_ms = 24;
        assert_eq!(app.settings().unwrap().pickup_interval_ms, 24);
    }

    #[test]
    fn mouse_capture_excludes_left_click_from_triggers_but_keeps_it_for_attacking() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.listening = Some(HotkeyField::Pickup);
        click(&ctx, &mut app, egui::PointerButton::Primary);
        assert_eq!(app.settings().unwrap().pickup, u32::from(b'G'));
        assert!(app.listening.is_some());
        click(&ctx, &mut app, egui::PointerButton::Extra1);
        assert_eq!(app.settings().unwrap().pickup, 5);
        app.listening = Some(HotkeyField::Spear);
        click(&ctx, &mut app, egui::PointerButton::Extra1);
        assert!(app.hotkey_conflict.is_some());
        app.resolve_hotkey_conflict(true);
        assert_eq!(app.settings().unwrap().spear, 5);
        assert_eq!(app.pickup.label, "—");
        let mut storage = TestStorage::default();
        eframe::App::save(&mut app, &mut storage);
        let mut reopened = App::new(&ctx);
        reopened.restore(&storage);
        assert_eq!(reopened.pickup.code, 0);
        assert_eq!(reopened.spear.code, 5);
        app.listening = Some(HotkeyField::Attack);
        click(&ctx, &mut app, egui::PointerButton::Secondary);
        assert_eq!(app.settings().unwrap().attack, 2);
        app.listening = Some(HotkeyField::Attack);
        click(&ctx, &mut app, egui::PointerButton::Primary);
        assert_eq!(app.settings().unwrap().attack, 1);
    }
}
