use crate::preferences;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

struct LogState {
    tx: Option<SyncSender<String>>,
    worker: Option<JoinHandle<()>>,
}

static LOGGER: OnceLock<Mutex<LogState>> = OnceLock::new();

pub fn init_tray_log() {
    let (tx, rx) = mpsc::sync_channel::<String>(256);
    let worker = std::thread::Builder::new()
        .name("SeamDrag_LogThread".into())
        .spawn(move || {
            let folder = preferences::folder();
            let path = folder.join("session.log");
            let old_path = folder.join("session.log.old");
            let _ = fs::create_dir_all(&folder);

            while let Ok(first) = rx.recv() {
                if let Ok(meta) = fs::metadata(&path) {
                    if meta.len() >= 1024 * 1024 {
                        let _ = fs::rename(&path, &old_path);
                    }
                }
                let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
                    continue;
                };
                let _ = writeln!(file, "{first}");
                while let Ok(line) = rx.try_recv() {
                    let _ = writeln!(file, "{line}");
                }
                let _ = file.flush();
            }
        })
        .ok();

    let cell = LOGGER.get_or_init(|| Mutex::new(LogState { tx: None, worker: None }));
    if let Ok(mut guard) = cell.lock() {
        guard.tx = Some(tx);
        guard.worker = worker;
    }
}

fn timestamp() -> String {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

pub fn log_line(msg: impl AsRef<str>) {
    let text = msg.as_ref();
    if let Some(cell) = LOGGER.get() {
        if let Ok(guard) = cell.lock() {
            if let Some(tx) = &guard.tx {
                let _ = tx.try_send(format!("{} {}", timestamp(), text));
                return;
            }
        }
    }
    println!("{text}");
}

pub fn shutdown_log() {
    if let Some(cell) = LOGGER.get() {
        let worker = {
            let Ok(mut guard) = cell.lock() else {
                return;
            };
            guard.tx.take();
            guard.worker.take()
        };
        if let Some(h) = worker {
            let _ = h.join();
        }
    }
}
