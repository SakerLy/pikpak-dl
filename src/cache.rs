//! Cache API theo file JSON trong .cache/ (cùng khóa md5 và định dạng với bản Python).
use chrono::{Local, NaiveDateTime, TimeDelta};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const CACHE_DURATION: i64 = 3600;

pub fn cache_dir() -> PathBuf {
    crate::config::BASE_DIR.join(".cache")
}

fn json_files() -> Vec<PathBuf> {
    std::fs::read_dir(cache_dir())
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect()
        })
        .unwrap_or_default()
}

pub fn init() {
    let _ = std::fs::create_dir_all(cache_dir());
    // File cache chỉ bị xóa khi đọc lại đúng khóa đó, nên dọn file cũ hơn 1 ngày
    let cutoff = SystemTime::now() - Duration::from_secs(86400);
    for f in json_files() {
        if std::fs::metadata(&f).and_then(|m| m.modified()).is_ok_and(|t| t < cutoff) {
            let _ = std::fs::remove_file(f);
        }
    }
}

fn cache_file(kind: &str, args: &[&str]) -> PathBuf {
    let mut parts = vec![kind];
    parts.extend_from_slice(args);
    let key = format!("{:x}", md5::compute(parts.join("_")));
    cache_dir().join(format!("{key}.json"))
}

fn iso(t: NaiveDateTime) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

pub fn get(kind: &str, args: &[&str]) -> Option<Value> {
    let file = cache_file(kind, args);
    let text = std::fs::read_to_string(&file).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    let expire = data
        .get("expire_time")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<NaiveDateTime>().ok())?;
    if Local::now().naive_local() > expire {
        let _ = std::fs::remove_file(file);
        return None;
    }
    data.get("data").cloned()
}

pub fn set(kind: &str, data: Value, args: &[&str], duration: Option<i64>) -> bool {
    let now = Local::now().naive_local();
    let body = json!({
        "data": data,
        "expire_time": iso(now + TimeDelta::seconds(duration.unwrap_or(CACHE_DURATION))),
        "created_at": iso(now),
    });
    std::fs::write(cache_file(kind, args), body.to_string()).is_ok()
}

pub fn clear_all() -> bool {
    json_files().into_iter().all(|f| std::fs::remove_file(f).is_ok())
}

/// (tổng byte, số file)
pub fn size() -> (u64, usize) {
    let files = json_files();
    let total = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    (total, files.len())
}

#[cfg(test)]
mod tests {
    #[test]
    fn key_matches_python_md5() {
        // hashlib.md5("share_info_abc_".encode()).hexdigest()
        let p = super::cache_file("share_info", &["abc", ""]);
        assert_eq!(
            p.file_name().unwrap().to_string_lossy(),
            format!("{:x}.json", md5::compute("share_info_abc_"))
        );
    }
}
