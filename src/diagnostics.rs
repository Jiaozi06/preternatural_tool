//! Hook and macro threads only update numeric peaks. Formatting and disk I/O
//! belong to a separate thread, including when the toolbox is in the tray.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const THRESHOLD: Duration = Duration::from_millis(50);
const INTERVAL: Duration = Duration::from_millis(250);
const MAX_BYTES: u64 = 1024 * 1024;
static FAILED: AtomicBool = AtomicBool::new(false);

pub struct Peak(&'static str, AtomicU64);

impl Peak {
    const fn new(label: &'static str) -> Self {
        Self(label, AtomicU64::new(0))
    }

    pub fn record(&self, elapsed: Duration) {
        if elapsed >= THRESHOLD {
            self.1.fetch_max(elapsed.as_millis() as u64, Relaxed);
        }
    }

    fn take(&self) -> u64 {
        self.1.swap(0, Relaxed)
    }
}

pub static KEYBOARD_PUMP: Peak = Peak::new("键盘线程超时");
pub static MOUSE_PUMP: Peak = Peak::new("鼠标线程超时");
pub static MOUSE_QUEUE: Peak = Peak::new("鼠标按键到达延迟");
pub static KEYBOARD_QUEUE: Peak = Peak::new("键盘事件到达延迟");
pub static KEYBOARD_CHAIN: Peak = Peak::new("键盘回调含后续钩子");
pub static MOUSE_CHAIN: Peak = Peak::new("鼠标按键回调含后续钩子");
pub static MACRO_LOOP: Peak = Peak::new("宏轮询间隔");
pub static SEND: Peak = Peak::new("SendInput耗时");
pub static DUAL_LATE: Peak = Peak::new("双鞭动作延后");
pub static SWITCH_LATE: Peak = Peak::new("鞭子瞬切动作延后");
const PEAKS: &[&Peak] = &[
    &KEYBOARD_PUMP,
    &MOUSE_PUMP,
    &MOUSE_QUEUE,
    &KEYBOARD_QUEUE,
    &KEYBOARD_CHAIN,
    &MOUSE_CHAIN,
    &MACRO_LOOP,
    &SEND,
    &DUAL_LATE,
    &SWITCH_LATE,
];

pub fn path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("LvwanMutationToolbox")
        .join("input-timing.log")
}

pub fn failed() -> bool {
    FAILED.load(Relaxed)
}

pub struct Recorder(Sender<()>, Option<JoinHandle<()>>);

impl Recorder {
    pub fn start() -> Option<Self> {
        FAILED.store(false, Relaxed);
        for peak in PEAKS {
            peak.take();
        }
        let (stop, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("input-timing".into())
            .spawn(move || {
                if write_session(&path(), rx).is_err() {
                    FAILED.store(true, Relaxed);
                }
            });
        match thread {
            Ok(thread) => Some(Self(stop, Some(thread))),
            Err(_) => {
                FAILED.store(true, Relaxed);
                None
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.0.send(());
        if let Some(thread) = self.1.take() {
            let _ = thread.join();
        }
    }
}

fn write_session(path: &Path, stop: mpsc::Receiver<()>) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    append(
        path,
        &format!(
            "{} 启动热键，250 ms 内各项峰值，阈值 50 ms",
            crate::WINDOW_TITLE
        ),
    )?;
    loop {
        let stopping = !matches!(stop.recv_timeout(INTERVAL), Err(RecvTimeoutError::Timeout));
        let mut samples = Vec::new();
        for peak in PEAKS {
            let ms = peak.take();
            if ms > 0 {
                samples.push(format!("{} {} ms", peak.0, ms));
            }
        }
        if !samples.is_empty() {
            append(path, &samples.join("，"))?;
        }
        if stopping {
            return append(path, "停止热键");
        }
    }
}

fn append(path: &Path, message: &str) -> io::Result<()> {
    if fs::metadata(path).is_ok_and(|meta| meta.len() >= MAX_BYTES) {
        fs::rename(path, path.with_extension("previous.log"))?;
    }
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    unsafe { GetLocalTime(&mut t) };
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(
        file,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}  {message}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_reports_only_the_largest_stall_per_interval() {
        let peak = Peak::new("test");
        peak.record(Duration::from_micros(49_999));
        assert_eq!(peak.take(), 0);
        peak.record(THRESHOLD);
        assert_eq!(peak.take(), 50);
        peak.record(Duration::from_millis(633));
        peak.record(Duration::from_millis(102));
        assert_eq!(peak.take(), 633);
        assert_eq!(peak.take(), 0);
    }

    #[test]
    fn stop_flushes_late_samples_to_a_local_file() {
        let path = std::env::temp_dir().join(format!("lvwan-{}-timing.log", std::process::id()));
        let (stop, rx) = mpsc::channel();
        SWITCH_LATE.record(Duration::from_millis(725));
        stop.send(()).unwrap();
        write_session(&path, rx).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert!(text.contains("鞭子瞬切动作延后 725 ms"));
        assert!(text.contains("停止热键"));
    }
}
