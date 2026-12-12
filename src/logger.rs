//! Log ra file theo từng lần chạy: logs/pikpak_tool_<ngày-giờ>.log, cắt ở 20MB
//! thành .log.N.tar.gz, chỉ giữ 30 lần chạy gần nhất (giống bản Python).
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use log::{Level, LevelFilter, Log, Metadata, Record};

pub const LEVELS: [&str; 4] = ["DEBUG", "INFO", "WARNING", "ERROR"];
const DEFAULT_LEVEL: &str = "INFO";
const LOG_PREFIX: &str = "pikpak_tool_";
const MAX_LOG_RUNS: usize = 30;
const MAX_BYTES: u64 = 20 * 1024 * 1024;
const BACKUP_COUNT: u32 = 10;

struct FileLog {
    state: Mutex<State>,
}

struct State {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

static LOGGER: OnceLock<FileLog> = OnceLock::new();
static CRATE: &str = env!("CARGO_CRATE_NAME");

pub fn log_dir() -> PathBuf {
    crate::config::BASE_DIR.join("logs")
}

pub fn log_file() -> Option<PathBuf> {
    LOGGER.get().map(|l| l.state.lock().unwrap().path.clone())
}

pub fn normalize_level(name: &str) -> String {
    let mut n = name.trim().to_uppercase();
    if n == "WARN" {
        n = "WARNING".into();
    }
    if LEVELS.contains(&n.as_str()) {
        n
    } else {
        DEFAULT_LEVEL.into()
    }
}

fn filter_of(level: &str) -> LevelFilter {
    match level {
        "DEBUG" => LevelFilter::Debug,
        "WARNING" => LevelFilter::Warn,
        "ERROR" => LevelFilter::Error,
        _ => LevelFilter::Info,
    }
}

fn name_of(f: LevelFilter) -> &'static str {
    match f {
        LevelFilter::Debug | LevelFilter::Trace => "DEBUG",
        LevelFilter::Warn => "WARNING",
        LevelFilter::Error | LevelFilter::Off => "ERROR",
        LevelFilter::Info => "INFO",
    }
}

/// Đổi cấp độ log ngay khi đang chạy. Trả về tên cấp độ đã áp dụng.
pub fn set_level(name: &str) -> String {
    let level = normalize_level(name);
    let f = filter_of(&level);
    if log::max_level() != f {
        log::set_max_level(f);
        log::info!("Log level: {level}");
    }
    level
}

fn level_from_config() -> String {
    std::fs::read_to_string(crate::config::config_file())
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("log_level").and_then(|x| x.as_str()).map(normalize_level))
        .unwrap_or_else(|| DEFAULT_LEVEL.into())
}

fn new_log_path(dir: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let mut path = dir.join(format!("{LOG_PREFIX}{stamp}.log"));
    let mut n = 1;
    while path.exists() {
        // Nhiều lần chạy trong cùng một giây: thêm số thứ tự cho khỏi ghi chung file
        path = dir.join(format!("{LOG_PREFIX}{stamp}_{n}.log"));
        n += 1;
    }
    path
}

fn cleanup_old_logs(dir: &Path, keep: usize) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut runs: std::collections::BTreeMap<String, Vec<PathBuf>> = Default::default();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with(LOG_PREFIX) || !name.contains(".log") {
            continue;
        }
        // pikpak_tool_<stamp>.log, .log.1.tar.gz ... thuộc cùng một lần chạy
        let run_id = name.split(".log").next().unwrap_or("").to_string();
        runs.entry(run_id).or_default().push(e.path());
    }
    if runs.len() > keep {
        let drop_n = runs.len() - keep;
        for files in runs.values().take(drop_n) {
            for f in files {
                let _ = fs::remove_file(f);
            }
        }
    }
}

/// Nén file log cũ thành tar.gz rồi xóa bản gốc.
fn compress(source: &Path, dest: &Path) -> std::io::Result<()> {
    let out = File::create(dest)?;
    let enc = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    let mut tar = tar::Builder::new(enc);
    let name = source.file_name().unwrap_or_default();
    tar.append_path_with_name(source, name)?;
    tar.into_inner()?.finish()?;
    fs::remove_file(source)
}

impl State {
    fn rotate(&mut self) {
        self.file = None;
        let base = self.path.to_string_lossy().to_string();
        let gz = |i: u32| PathBuf::from(format!("{base}.{i}.tar.gz"));
        for i in (1..BACKUP_COUNT).rev() {
            if gz(i).exists() {
                let _ = fs::rename(gz(i), gz(i + 1));
            }
        }
        let _ = compress(&self.path, &gz(1));
        self.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        self.size = 0;
    }
}

impl Log for FileLog {
    fn enabled(&self, m: &Metadata) -> bool {
        // Chỉ log của chương trình này, không lẫn log nội bộ của reqwest/hyper
        m.level() <= log::max_level() && m.target().starts_with(CRATE)
    }

    fn log(&self, r: &Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let level = match r.level() {
            Level::Error => "ERROR",
            Level::Warn => "WARNING",
            Level::Info => "INFO",
            _ => "DEBUG",
        };
        let module = r.module_path().unwrap_or("").trim_start_matches(CRATE).trim_start_matches("::");
        let line = format!(
            "{} | {:<8} | PikPakTool:{} - {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            level,
            if module.is_empty() { "main" } else { module },
            r.args()
        );
        let mut st = self.state.lock().unwrap();
        if st.size + line.len() as u64 > MAX_BYTES && st.size > 0 {
            st.rotate();
        }
        if let Some(f) = st.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() {
                st.size += line.len() as u64;
            }
        }
    }

    fn flush(&self) {
        if let Some(f) = self.state.lock().unwrap().file.as_mut() {
            let _ = f.flush();
        }
    }
}

pub fn init() -> Option<PathBuf> {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);
    let path = new_log_path(&dir);
    let file = OpenOptions::new().create(true).append(true).open(&path).ok();
    let logger = LOGGER.get_or_init(|| FileLog {
        state: Mutex::new(State { path: path.clone(), file, size: 0 }),
    });
    let _ = log::set_logger(logger);
    log::set_max_level(filter_of(&level_from_config()));
    cleanup_old_logs(&dir, MAX_LOG_RUNS);
    log::info!(
        "Log: {} | Level: {} | Rust build {} | {} {}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        name_of(log::max_level()),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_names() {
        assert_eq!(normalize_level("warn"), "WARNING");
        assert_eq!(normalize_level(" debug "), "DEBUG");
        assert_eq!(normalize_level("nope"), "INFO");
    }

    #[test]
    fn keeps_only_recent_runs() {
        let dir = std::env::temp_dir().join(format!("pp_logs_{}", fastrand::u64(..)));
        fs::create_dir_all(&dir).unwrap();
        for s in ["2026-01-01_00-00-00", "2026-01-02_00-00-00", "2026-01-03_00-00-00"] {
            File::create(dir.join(format!("{LOG_PREFIX}{s}.log"))).unwrap();
        }
        File::create(dir.join(format!("{LOG_PREFIX}2026-01-01_00-00-00.log.1.tar.gz"))).unwrap();
        cleanup_old_logs(&dir, 2);
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
